use std::collections::BTreeMap;
use std::path::Path;

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};

use super::*;
use crate::journal::Journal;

const MEMBERS: [u64; 3] = [1, 2, 3];

/// A node's journal, and the log it holds as of the last sync: the last entry its snapshot
/// covers, and the entries after it.
struct Disk {
    journal: Journal,
    log: (usize, Vec<Entry>),
}

/// Node `id`'s replica as its journal in `dir` holds it, and the journal. `committed` stands in for
/// the store.
fn open(dir: &Path, id: u64, committed: &[Entry]) -> (Replica, Disk) {
    let (journal, mut saved) = Journal::open(&dir.join(id.to_string())).unwrap();
    let mut saved = saved.remove(&0).unwrap_or_default();
    let covered = usize::try_from(saved.snapshot.get_metadata().index).unwrap();
    if saved.stored {
        saved.snapshot.data = built(&committed[..covered]);
    }
    let log = (covered, saved.entries.clone());
    let replica = Replica::new(saved, id, &MEMBERS, 0).unwrap();
    (replica, Disk { journal, log })
}

#[test]
fn recovery_uses_the_durable_log_term_without_committing_the_tail() {
    // A crash can leave the snapshot or the next entry intact but lose
    // the following HardState. A vote belongs only to its recorded term.
    for (tail, saved_term, term, vote) in [
        (&[][..], 3, 5, 0),
        (&[5, 7], 5, 7, 0),
        (&[5, 7], 7, 7, 2),
        (&[5, 7], 8, 8, 2),
    ] {
        let saved = Saved {
            snapshot: Snapshot {
                metadata: Some(SnapshotMetadata {
                    index: 9,
                    term: 5,
                    ..SnapshotMetadata::default()
                }),
                ..Snapshot::default()
            },
            entries: (10..)
                .zip(tail)
                .map(|(index, &term)| Entry {
                    index,
                    term,
                    ..Entry::default()
                })
                .collect(),
            state: HardState {
                term: saved_term,
                vote: 2,
                commit: 4,
            },
            stored: false,
        };
        let replica = Replica::new(saved, 1, &MEMBERS, 0).unwrap();
        assert_eq!(replica.term(), term);
        assert_eq!(replica.node.raft.vote, vote);
        assert_eq!(replica.commit_index(), 9);
    }
}

#[test]
fn bounded_log_reads_match_raft_even_at_entry_boundaries() {
    let mut replica = Replica::new(Saved::default(), 1, &MEMBERS, 0).unwrap();
    let log = replica.node.mut_store();
    for index in 1..=5 {
        log.append(&[Entry {
            index,
            term: 2,
            data: vec![7; 113],
            ..Entry::default()
        }]);
    }
    for limit in (0..=630).map(Some).chain([None, Some(u64::MAX)]) {
        let mut expected = log.entries.clone();
        raft::util::limit_size(&mut expected, limit);
        assert_eq!(
            log.entries(1, 6, limit, GetEntriesContext::empty(false))
                .unwrap(),
            expected
        );
    }
}

#[test]
fn random_faults_never_change_a_committed_entry() {
    let dir = tempfile::tempdir().unwrap();
    let (mut nodes, mut disks) = (BTreeMap::new(), BTreeMap::new());
    for id in MEMBERS {
        let (replica, disk) = open(dir.path(), id, &[]);
        nodes.insert(id, replica);
        disks.insert(id, disk);
    }
    let mut network = Vec::new();
    let seed =
        std::env::var("COLOSSAL_SEED").map_or(0, |value| value.parse().expect("numeric seed"));
    let mut random = ChaCha20Rng::seed_from_u64(seed);
    let mut pick = |n: usize| random.next_u32() as usize % n;
    let mut committed = Vec::new();
    let mut leaders = BTreeMap::new();
    let mut cut = None;
    let mut stalled = None;

    for step in 0..3_000_u32 {
        let id = MEMBERS[pick(3)];
        let node = nodes.get_mut(&id).unwrap();
        match pick(40) {
            0 => node.campaign().unwrap(),
            1 => node.tick(),
            2..=7 if node.is_leader() => {
                node.propose(step.to_le_bytes().to_vec()).unwrap();
            }
            // The node crashes, losing what it hadn't written, and restarts from its journal.
            8 => {
                disks.remove(&id);
                let (replica, disk) = open(dir.path(), id, &committed);
                nodes.insert(id, replica);
                disks.insert(id, disk);
            }
            // The node snapshots what it has applied, and trims its log behind it.
            9 if node.applied() > node.snapshot().0 => {
                let applied = node.applied();
                let state = built(&committed[..usize::try_from(applied).unwrap()]);
                node.cover(applied);
                node.compact(applied, state).unwrap();
            }
            // A node is cut off from the others for a while, or rejoins them.
            10 => cut = if cut.is_some() { None } else { Some(id) },
            // A node's disk stalls for a while, and what it writes meanwhile isn't durable.
            11 => stalled = if stalled.is_some() { None } else { Some(id) },
            // Messages arrive in any order. Some are lost, and some arrive twice.
            _ if !network.is_empty() => {
                let message: Message = network.swap_remove(pick(network.len()));
                if pick(10) == 0 {
                    network.push(message.clone());
                }
                let reachable = ![message.from, message.to].contains(&cut.unwrap_or(0));
                if reachable && pick(10) != 0 {
                    nodes
                        .get_mut(&message.to)
                        .unwrap()
                        .receive(message)
                        .unwrap();
                }
            }
            _ => {}
        }
        advance(&mut nodes, &mut disks, &mut network, stalled);
        check(&nodes, &disks, &mut committed, &mut leaders);
    }
    assert!(
        committed.len() > 10,
        "seed {seed} committed only {} entries",
        committed.len()
    );

    // Once the faults stop, the clocks run until a node leads the latest term, and it brings
    // every node up to date.
    let latest_leader = |nodes: &BTreeMap<u64, Replica>| {
        let latest = nodes.values().map(Replica::term).max();
        let leader = nodes.iter().find(|(_, node)| node.is_leader());
        leader
            .filter(|(_, node)| Some(node.term()) == latest)
            .map(|(&id, _)| id)
    };
    let mut ticks = 0;
    let leader = loop {
        if let Some(leader) = latest_leader(&nodes) {
            break leader;
        }
        ticks += 1;
        assert!(ticks < 1_000, "no leader after {ticks} ticks");
        for node in nodes.values_mut() {
            node.tick();
        }
        deliver_all(&mut nodes, &mut disks, &mut network);
    };
    let proposer = nodes.get_mut(&leader).unwrap();
    proposer.propose(b"last".to_vec()).unwrap();
    deliver_all(&mut nodes, &mut disks, &mut network);
    // A follower that lost what the leader last sent it waits for a heartbeat.
    for _ in 0..10 {
        nodes.get_mut(&leader).unwrap().tick();
        deliver_all(&mut nodes, &mut disks, &mut network);
    }
    check(&nodes, &disks, &mut committed, &mut leaders);
    for node in nodes.values() {
        let covered = usize::try_from(node.snapshot().0).unwrap();
        assert_eq!(after_snapshot(node), committed[covered..]);
    }
}

#[test]
fn a_follower_behind_by_one_compaction_needs_no_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (mut nodes, mut disks) = (BTreeMap::new(), BTreeMap::new());
    for id in MEMBERS {
        let (replica, disk) = open(dir.path(), id, &[]);
        nodes.insert(id, replica);
        disks.insert(id, disk);
    }
    nodes.get_mut(&1).unwrap().campaign().unwrap();
    deliver_all(&mut nodes, &mut disks, &mut Vec::new());

    for (compactions, needs_snapshot) in [(1, false), (2, true)] {
        let mut away = nodes.remove(&3).unwrap();
        for _ in 0..compactions {
            for _ in 0..3 {
                let leader = nodes.get_mut(&1).unwrap();
                leader.propose(b"entry".to_vec()).unwrap();
                let mut network = Vec::new();
                advance(&mut nodes, &mut disks, &mut network, None);
                while let Some(message) = network.pop() {
                    if let Some(node) = nodes.get_mut(&message.to) {
                        node.receive(message).unwrap();
                    }
                    advance(&mut nodes, &mut disks, &mut network, None);
                }
            }
            let leader = nodes.get_mut(&1).unwrap();
            leader.cover(leader.applied());
            leader.compact(leader.applied(), Vec::new()).unwrap();
        }
        away.advance();
        nodes.insert(3, away);

        let mut snapshots = 0;
        for _ in 0..5 {
            nodes.get_mut(&1).unwrap().tick();
            let mut network = Vec::new();
            advance(&mut nodes, &mut disks, &mut network, None);
            while let Some(message) = network.pop() {
                snapshots += usize::from(message.msg_type() == MessageType::MsgSnapshot);
                nodes
                    .get_mut(&message.to)
                    .unwrap()
                    .receive(message)
                    .unwrap();
                advance(&mut nodes, &mut disks, &mut network, None);
            }
        }
        assert_eq!(nodes[&3].applied(), nodes[&1].applied());
        assert_eq!(snapshots > 0, needs_snapshot);
    }
}

#[test]
fn elections_have_reproducible_independent_streams_per_partition() {
    let draws = |group| {
        let mut node = Replica::new(Saved::default(), 1, &MEMBERS, group).unwrap();
        (0..10).map(|_| node.random.next_u32()).collect::<Vec<_>>()
    };
    assert_eq!(draws(0), draws(0));
    assert_ne!(draws(0), draws(1));
}

/// What a stand-in for the runtime builds from `entries`: their data, in order.
fn built(entries: &[Entry]) -> Vec<u8> {
    entries
        .iter()
        .flat_map(|entry| entry.data.clone())
        .collect()
}

fn after_snapshot(node: &Replica) -> Vec<Entry> {
    let mut entries = node.node.raft.raft_log.all_entries();
    entries.retain(|entry| entry.index > node.snapshot().0);
    entries
}

/// Advances every node, and persists what each wrote, except node `stalled`.
fn advance(
    nodes: &mut BTreeMap<u64, Replica>,
    disks: &mut BTreeMap<u64, Disk>,
    network: &mut Vec<Message>,
    stalled: Option<u64>,
) {
    for (id, node) in nodes.iter_mut() {
        node.advance();
        let writes = if stalled == Some(*id) {
            Vec::new()
        } else {
            node.take_writes()
        };
        if !writes.is_empty() {
            let disk = disks.get_mut(id).unwrap();
            disk.journal.write(0, writes).unwrap();
            disk.journal.sync().unwrap();
            let covered = usize::try_from(node.snapshot().0).unwrap();
            disk.log = (covered, after_snapshot(node));
            node.persisted();
            node.advance();
        }
        node.fill_snapshots(|_| Ok(())).unwrap();
        network.extend(node.take_messages(false));
    }
}

fn deliver_all(
    nodes: &mut BTreeMap<u64, Replica>,
    disks: &mut BTreeMap<u64, Disk>,
    network: &mut Vec<Message>,
) {
    advance(nodes, disks, network, None);
    while let Some(message) = network.pop() {
        nodes
            .get_mut(&message.to)
            .unwrap()
            .receive(message)
            .unwrap();
        advance(nodes, disks, network, None);
    }
}

/// Raft's safety rules: one leader per term, agreement on every committed entry, and a
/// majority holding each one on disk, in its log or in a snapshot of what it built.
fn check(
    nodes: &BTreeMap<u64, Replica>,
    disks: &BTreeMap<u64, Disk>,
    committed: &mut Vec<Entry>,
    leaders: &mut BTreeMap<u64, u64>,
) {
    for (&id, node) in nodes {
        let raft = &node.node.raft;
        if node.is_leader() {
            let term = raft.term;
            assert_eq!(
                *leaders.entry(term).or_insert(id),
                id,
                "two leaders in {term}"
            );
        }
        let (covered, state) = node.snapshot();
        let covered = usize::try_from(covered).unwrap();
        assert!(
            covered <= committed.len(),
            "node {id} snapshots the unknown"
        );
        assert_eq!(state, built(&committed[..covered]), "node {id}'s snapshot");
        let log = after_snapshot(node);
        let commit = usize::try_from(node.commit_index()).unwrap();
        let known = &log[..commit - covered];
        let shared = commit.min(committed.len());
        let disagrees = known[..shared - covered] != committed[covered..shared];
        assert!(!disagrees, "node {id} disagrees");
        if commit > committed.len() {
            committed.extend_from_slice(&known[committed.len() - covered..]);
        }
    }
    for (i, entry) in committed.iter().enumerate() {
        let holders = disks.values().filter(
            |Disk {
                 log: (covered, log),
                 ..
             }| { i < *covered || log.get(i - covered) == Some(entry) },
        );
        assert!(holders.count() >= 2, "entry {} is on too few disks", i + 1);
    }
}
