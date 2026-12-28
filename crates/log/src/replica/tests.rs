use std::collections::BTreeMap;
use std::path::Path;

use raft::eraftpb::{Snapshot, SnapshotMetadata};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};

use super::compaction::MAX_TRIMMED;
use super::*;
use crate::journal::Journal;

const MEMBERS: [u64; 3] = [1, 2, 3];

/// A node's journal, and the log it holds as of the last sync: the last entry its snapshot
/// covers, and the entries after it.
pub(super) struct Disk {
    journal: Journal,
    log: (usize, Vec<Entry>),
}

/// Node `id`'s replica as its journal in `dir` holds it, and the journal. `committed` stands in for
/// the store.
fn open(dir: &Path, id: u64, committed: &[Entry]) -> (Replica, Disk) {
    let (journal, mut saved) = Journal::open(&dir.join(id.to_string())).unwrap();
    let mut saved = saved.remove(&0).unwrap_or_default();
    let covered = usize::try_from(saved.snapshot.get_metadata().index).unwrap();
    if saved.snapshot.data.is_empty() {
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
        };
        let replica = Replica::new(saved, 1, &MEMBERS, 0).unwrap();
        assert_eq!(replica.term(), term);
        assert_eq!(replica.node.raft.vote, vote);
        assert_eq!(replica.commit_index(), 9);
    }
}

#[test]
fn random_faults_never_change_a_committed_entry() {
    let dir = tempfile::tempdir().unwrap();
    let mut group = Faulty::open(dir.path());
    let seed =
        std::env::var("COLOSSAL_SEED").map_or(0, |value| value.parse().expect("numeric seed"));
    let mut random = ChaCha20Rng::seed_from_u64(seed);
    let mut pick = |n: usize| random.next_u32() as usize % n;
    for step in 0..3_000 {
        group.step(step, &mut pick);
        group.check();
    }
    let count = group.committed.len();
    assert!(count > 10, "seed {seed} committed only {count} entries");

    group.settle();
    group.check();
    for node in group.nodes.values() {
        let covered = usize::try_from(node.snapshot().0).unwrap();
        assert_eq!(after_snapshot(node), group.committed[covered..]);
    }
}

/// Starts a fault at node `id`, or ends the one there is.
fn toggle(fault: &mut Option<u64>, id: u64) {
    *fault = if fault.is_some() { None } else { Some(id) };
}

/// Three nodes that crash and stall, on a network that loses, repeats and reorders messages.
struct Faulty<'a> {
    dir: &'a Path,
    nodes: Nodes,
    disks: Disks,
    network: Vec<Message>,
    committed: Vec<Entry>,
    /// Who led each term.
    leaders: BTreeMap<u64, u64>,
    /// The node cut off from the others.
    cut: Option<u64>,
    /// The node whose disk stalls, so that what it writes meanwhile isn't durable.
    stalled: Option<u64>,
}

impl<'a> Faulty<'a> {
    fn open(dir: &'a Path) -> Self {
        let mut group = Self {
            dir,
            nodes: Nodes::new(),
            disks: Disks::new(),
            network: Vec::new(),
            committed: Vec::new(),
            leaders: BTreeMap::new(),
            cut: None,
            stalled: None,
        };
        for id in MEMBERS {
            group.start(id);
        }
        group
    }

    /// Starts a node from its journal, without what it hadn't written.
    fn start(&mut self, id: u64) {
        self.disks.remove(&id);
        let (replica, disk) = open(self.dir, id, &self.committed);
        self.nodes.insert(id, replica);
        self.disks.insert(id, disk);
    }

    fn step(&mut self, step: u32, pick: &mut impl FnMut(usize) -> usize) {
        let id = MEMBERS[pick(3)];
        let node = self.nodes.get_mut(&id).unwrap();
        match pick(40) {
            0 => node.campaign().unwrap(),
            1 => node.tick(),
            2..=7 if node.is_leader() => {
                node.propose(step.to_le_bytes().to_vec()).unwrap();
            }
            8 => self.start(id),
            // The node snapshots what it has applied, and trims its log behind it.
            9 if node.applied() > node.snapshot().0 => {
                let applied = node.applied();
                let state = built(&self.committed[..usize::try_from(applied).unwrap()]);
                node.cover(applied);
                node.compact(applied, state).unwrap();
            }
            10 => toggle(&mut self.cut, id),
            11 => toggle(&mut self.stalled, id),
            _ if !self.network.is_empty() => self.deliver_one(pick),
            _ => {}
        }
        advance(
            &mut self.nodes,
            &mut self.disks,
            &mut self.network,
            self.stalled,
        );
    }

    /// Messages arrive in any order. Some are lost, and some arrive twice.
    fn deliver_one(&mut self, pick: &mut impl FnMut(usize) -> usize) {
        let message = self.network.swap_remove(pick(self.network.len()));
        if pick(10) == 0 {
            self.network.push(message.clone());
        }
        let reachable = ![message.from, message.to].contains(&self.cut.unwrap_or(0));
        if reachable && pick(10) != 0 {
            let node = self.nodes.get_mut(&message.to).unwrap();
            node.receive(message).unwrap();
        }
    }

    /// Once the faults stop, the clocks run until a node leads the latest term, and it brings
    /// every node up to date.
    fn settle(&mut self) {
        let mut ticks = 0;
        let leader = loop {
            if let Some(leader) = self.latest_leader() {
                break leader;
            }
            ticks += 1;
            assert!(ticks < 1_000, "no leader after {ticks} ticks");
            for node in self.nodes.values_mut() {
                node.tick();
            }
            self.deliver_all();
        };
        let proposer = self.nodes.get_mut(&leader).unwrap();
        proposer.propose(b"last".to_vec()).unwrap();
        self.deliver_all();
        // A follower that lost what the leader last sent it waits for a heartbeat.
        for _ in 0..10 {
            self.nodes.get_mut(&leader).unwrap().tick();
            self.deliver_all();
        }
    }

    fn latest_leader(&self) -> Option<u64> {
        let latest = self.nodes.values().map(Replica::term).max();
        let mut nodes = self.nodes.iter();
        let (&id, leader) = nodes.find(|(_, node)| node.is_leader())?;
        (Some(leader.term()) == latest).then_some(id)
    }

    fn deliver_all(&mut self) {
        advance(&mut self.nodes, &mut self.disks, &mut self.network, None);
        while let Some(message) = self.network.pop() {
            let node = self.nodes.get_mut(&message.to).unwrap();
            node.receive(message).unwrap();
            advance(&mut self.nodes, &mut self.disks, &mut self.network, None);
        }
    }

    /// Raft's safety rules: one leader per term, agreement on every committed entry, and a
    /// majority holding each one on disk, in its log or in a snapshot of what it built.
    fn check(&mut self) {
        let committed = &mut self.committed;
        for (&id, node) in &self.nodes {
            let raft = &node.node.raft;
            if node.is_leader() {
                let term = raft.term;
                assert_eq!(
                    *self.leaders.entry(term).or_insert(id),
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
            let holders = self.disks.values().filter(
                |Disk {
                     log: (covered, log),
                     ..
                 }| { i < *covered || log.get(i - covered) == Some(entry) },
            );
            assert!(holders.count() >= 2, "entry {} is on too few disks", i + 1);
        }
    }
}

#[test]
fn a_follower_behind_by_one_compaction_needs_no_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (mut nodes, mut disks) = elected(dir.path());
    for (compactions, needs_snapshot) in [(1, false), (2, true)] {
        let away = nodes.remove(&3).unwrap();
        compact(&mut nodes, &mut disks, compactions);
        nodes.insert(3, away);
        let snapshots = catch_up(&mut nodes, &mut disks);
        assert_eq!(!snapshots.is_empty(), needs_snapshot);
        for snapshot in snapshots {
            nodes.get_mut(&3).unwrap().receive(snapshot).unwrap();
        }
        assert!(catch_up(&mut nodes, &mut disks).is_empty());
        assert_eq!(nodes[&3].applied(), nodes[&1].applied());
    }
}

#[test]
fn a_leader_keeps_what_a_follower_needs_after_its_snapshot() {
    for (trimmed_bytes, needs_another) in [(0, false), (MAX_TRIMMED, true)] {
        let dir = tempfile::tempdir().unwrap();
        let (mut nodes, mut disks) = elected(dir.path());
        let away = nodes.remove(&3).unwrap();
        compact(&mut nodes, &mut disks, 2);
        nodes.insert(3, away);
        let snapshot = catch_up(&mut nodes, &mut disks).pop().unwrap();

        let away = nodes.remove(&3).unwrap();
        compact(&mut nodes, &mut disks, 2);
        nodes.get_mut(&1).unwrap().node.mut_store().trimmed_bytes += trimmed_bytes;
        compact(&mut nodes, &mut disks, 1);
        if !needs_another {
            let covered = snapshot.get_snapshot().get_metadata().index;
            assert_eq!(nodes[&1].node.store().freed.0, covered);
        }
        nodes.insert(3, away);
        nodes.get_mut(&3).unwrap().receive(snapshot).unwrap();
        let another = catch_up(&mut nodes, &mut disks);
        assert_eq!(!another.is_empty(), needs_another);
        if !needs_another {
            assert_eq!(nodes[&3].applied(), nodes[&1].applied());
            compact(&mut nodes, &mut disks, 1);
            let leader = nodes.get_mut(&1).unwrap();
            assert_eq!(leader.node.store().freed.0, leader.applied() - 3);
        }
    }
}

#[test]
fn a_snapshot_that_did_not_arrive_is_offered_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut nodes, mut disks) = elected(dir.path());
    let mut follower = nodes.remove(&3).unwrap();
    compact(&mut nodes, &mut disks, 2);
    let mut leader = nodes.remove(&1).unwrap();
    let term = leader.term();
    let mut offers = |has_arrived| {
        let mut offers = 0;
        for _ in 0..5 {
            leader.tick();
            leader.advance();
            for snapshot in leader.take_snapshots() {
                offers += 1;
                leader.snapshot_sent(snapshot.to, term, has_arrived);
            }
            for message in leader.take_messages() {
                if message.to == 3 {
                    follower.receive(message).unwrap();
                }
            }
            follower.advance();
            for answer in follower.take_messages() {
                leader.receive(answer).unwrap();
            }
        }
        offers
    };
    let offered = offers(false);
    assert!(offered > 1, "offered {offered} times");
}

#[test]
fn a_follower_that_was_stopped_answers_all_its_heartbeats_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let (mut nodes, _disks) = elected(dir.path());
    let (mut leader, mut follower) = (nodes.remove(&1).unwrap(), nodes.remove(&3).unwrap());
    for token in 1..=10 {
        leader.read_index(token);
    }
    leader.advance();
    let mut heartbeats = leader.take_messages();
    heartbeats.retain(|message| message.to == 3);
    assert_eq!(heartbeats.len(), 10);
    for heartbeat in heartbeats {
        follower.receive(heartbeat).unwrap();
        follower.advance();
    }
    let mut answers = follower.take_messages();
    assert_eq!(answers.len(), 1);
    leader.receive(answers.remove(0)).unwrap();
    leader.advance();
    assert_eq!(leader.confirmed_read(), 10);
}

#[test]
fn a_node_that_was_cut_off_comes_back_without_an_election() {
    let dir = tempfile::tempdir().unwrap();
    let mut group = Faulty::open(dir.path());
    group.settle();
    let leader = group.latest_leader().unwrap();
    let term = group.nodes[&leader].term();
    let away = if leader == 1 { 2 } else { 1 };
    for _ in 0..100 {
        group.nodes.get_mut(&away).unwrap().tick();
        advance(&mut group.nodes, &mut group.disks, &mut group.network, None);
        group.network.clear();
    }
    group.settle();
    assert_eq!(group.latest_leader(), Some(leader));
    assert_eq!(group.nodes[&leader].term(), term);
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

pub(super) type Nodes = BTreeMap<u64, Replica>;
pub(super) type Disks = BTreeMap<u64, Disk>;

/// Three nodes, of which node 1 leads.
pub(super) fn elected(dir: &Path) -> (Nodes, Disks) {
    let (mut nodes, mut disks) = (Nodes::new(), Disks::new());
    for id in MEMBERS {
        let (replica, disk) = open(dir, id, &[]);
        nodes.insert(id, replica);
        disks.insert(id, disk);
    }
    nodes.get_mut(&1).unwrap().campaign().unwrap();
    exchange(&mut nodes, &mut disks);
    (nodes, disks)
}

/// Has the leader compact its log after every three entries, this many times.
fn compact(nodes: &mut Nodes, disks: &mut Disks, times: usize) {
    for _ in 0..times {
        for _ in 0..3 {
            let leader = nodes.get_mut(&1).unwrap();
            leader.propose(b"entry".to_vec()).unwrap();
            exchange(nodes, disks);
        }
        let leader = nodes.get_mut(&1).unwrap();
        leader.cover(leader.applied());
        leader.compact(leader.applied(), Vec::new()).unwrap();
    }
}

/// Gives node 1 time to send the others what they lack. Returns the snapshots, undelivered.
fn catch_up(nodes: &mut Nodes, disks: &mut Disks) -> Vec<Message> {
    let mut snapshots = Vec::new();
    for _ in 0..5 {
        nodes.get_mut(&1).unwrap().tick();
        snapshots.extend(exchange(nodes, disks));
    }
    snapshots
}

/// Delivers what the nodes send each other, except snapshots, which it returns.
pub(super) fn exchange(nodes: &mut Nodes, disks: &mut Disks) -> Vec<Message> {
    let (mut network, mut snapshots) = (Vec::new(), Vec::new());
    loop {
        advance(nodes, disks, &mut network, None);
        let Some(message) = network.pop() else {
            return snapshots;
        };
        if message.msg_type() == MessageType::MsgSnapshot {
            snapshots.push(message);
        } else if let Some(node) = nodes.get_mut(&message.to) {
            node.receive(message).unwrap();
        }
    }
}

/// What a stand-in for the state builds from `entries`: their data, in order.
fn built(entries: &[Entry]) -> Vec<u8> {
    entries
        .iter()
        .flat_map(|entry| entry.data.clone())
        .collect()
}

pub(super) fn after_snapshot(node: &Replica) -> Vec<Entry> {
    let mut entries = node.node.raft.raft_log.all_entries();
    entries.retain(|entry| entry.index > node.snapshot().0);
    entries
}

/// Advances every node, and persists what each wrote, except node `stalled`.
fn advance(nodes: &mut Nodes, disks: &mut Disks, network: &mut Vec<Message>, stalled: Option<u64>) {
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
        network.extend(node.take_messages());
        for snapshot in node.take_snapshots() {
            // It may get lost. Then the follower turns down the entries after it, and the leader
            // sends another.
            node.snapshot_sent(snapshot.to, node.term(), true);
            network.push(snapshot);
        }
    }
}
