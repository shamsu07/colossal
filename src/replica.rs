//! One node's replica of the journal, driven by raft-rs.
//!
//! raft-rs does no I/O: the replica persists what it has ready to the journal and queues its
//! messages for the caller to deliver, which may lose, repeat or reorder them.
//!
//! The log starts from a snapshot of the state it built, which the caller makes and the replica
//! keeps (L2-D5). A leader sends a follower its snapshot in place of entries it no longer holds,
//! as etcd and TiKV do, once the caller has added what it keeps outside the journal.
//!
//! Groups elect their own leaders, as etcd and TiKV run Raft (L3-D1). Pre-vote keeps a node that
//! can't win from disrupting a leader, and check-quorum makes a leader cut off from its majority
//! step down. Elections time out after 10 to 20 ticks, ten times the heartbeat, as etcd suggests.
//!
//! raft-rs draws each election timeout from the thread's random generator, which nothing can seed.
//! The replica draws them again from a generator seeded with its node's id, so that a simulated
//! run is the same every time its seed runs.

use std::mem;
use std::path::Path;

use raft::eraftpb::{ConfState, Entry, Message, MessageType, Snapshot, SnapshotMetadata};
use raft::{
    Config, GetEntriesContext, RaftState, RawNode, SnapshotStatus, StateRole, Storage, StorageError,
};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use slog::{Discard, Logger, o};

use crate::journal::Journal;
use crate::{Error, Result};

const ELECTION_TICKS: usize = 10;

pub(crate) struct Replica {
    node: RawNode<Log>,
    journal: Journal,
    outbox: Vec<Message>,
    /// Snapshots to send, held until the caller fills them in.
    snapshots: Vec<Message>,
    random: ChaCha20Rng,
    /// raft-rs draws a new timeout whenever its term or role changes, so the replica does too.
    drawn: Option<(u64, StateRole)>,
}

impl Replica {
    pub(crate) fn open(path: &Path, id: u64, members: &[u64]) -> Result<Self> {
        if !members.contains(&id) {
            return Err(Error::NotMember(id));
        }
        let (journal, snapshot, entries, mut state) = Journal::open(path)?;
        // The journal saves the commit index only with a new term or vote, and a snapshot holds
        // only what has committed.
        state.commit = state.commit.max(snapshot.get_metadata().index);
        let storage = Log {
            state: RaftState::new(state, ConfState::from((members.to_vec(), Vec::new()))),
            snapshot,
            entries,
        };
        let config = Config {
            id,
            election_tick: ELECTION_TICKS,
            heartbeat_tick: 1,
            pre_vote: true,
            check_quorum: true,
            max_size_per_msg: 1 << 20,
            ..Config::default()
        };
        let node = RawNode::new(&config, storage, &Logger::root(Discard, o!()))?;
        Ok(Self {
            node,
            journal,
            outbox: Vec::new(),
            snapshots: Vec::new(),
            random: ChaCha20Rng::seed_from_u64(id),
            drawn: None,
        })
    }

    pub(crate) fn leader(&self) -> Option<u64> {
        let leader = self.node.raft.leader_id;
        (leader != raft::INVALID_ID).then_some(leader)
    }

    pub(crate) fn term(&self) -> u64 {
        self.node.raft.term
    }

    pub(crate) fn is_leader(&self) -> bool {
        self.node.raft.state == StateRole::Leader
    }

    /// Leads, and has committed an entry of its own term, so its log holds everything earlier
    /// leaders committed (review 2.2).
    pub(crate) fn can_serve(&self) -> bool {
        self.is_leader() && self.node.raft.commit_to_current_term()
    }

    pub(crate) fn commit_index(&self) -> u64 {
        self.node.raft.raft_log.committed
    }

    /// Starts an election at once, skipping pre-vote and the followers' leases as a leadership
    /// transfer does: how the controller designates a leader (L3-D1). A candidate ignores it.
    pub(crate) fn campaign(&mut self) -> Result<()> {
        let id = self.node.raft.id;
        let mut timeout = Message::default();
        timeout.set_msg_type(MessageType::MsgTimeoutNow);
        timeout.from = id;
        timeout.to = id;
        Ok(self.node.step(timeout)?)
    }

    pub(crate) fn tick(&mut self) {
        self.draw_timeout();
        self.node.tick();
        self.draw_timeout();
    }

    fn draw_timeout(&mut self) {
        let raft = &mut self.node.raft;
        let role = Some((raft.term, raft.state));
        if self.drawn != role {
            self.drawn = role;
            let draw = usize::try_from(self.random.next_u32()).expect("a u32 fits in a usize");
            raft.set_randomized_election_timeout(ELECTION_TICKS + draw % ELECTION_TICKS);
        }
    }

    /// Returns the new entry's index.
    pub(crate) fn propose(&mut self, records: Vec<u8>) -> Result<u64> {
        self.node.propose(Vec::new(), records)?;
        Ok(self.node.raft.raft_log.last_index())
    }

    pub(crate) fn receive(&mut self, message: Message) -> Result<()> {
        Ok(self.node.step(message)?)
    }

    pub(crate) fn take_messages(&mut self) -> Vec<Message> {
        let messages = mem::take(&mut self.outbox);
        for message in &messages {
            if message.msg_type() == MessageType::MsgSnapshot {
                // The caller may lose it. If it does, the follower turns down the entries after
                // it, and the leader sends a snapshot again.
                self.node
                    .report_snapshot(message.to, SnapshotStatus::Finish);
            }
        }
        messages
    }

    /// Runs raft-rs's ready loop and returns the newly committed entries, oldest first.
    pub(crate) fn advance(&mut self) -> Result<Vec<Entry>> {
        let mut committed = Vec::new();
        while self.node.has_ready() {
            let mut ready = self.node.ready();
            if !ready.snapshot().is_empty() {
                self.journal.restore(ready.snapshot())?;
                self.node.mut_store().restore(ready.snapshot().clone());
            }
            self.send(ready.take_messages());
            committed.extend(ready.take_committed_entries());
            self.journal.append(ready.entries())?;
            self.node.mut_store().append(ready.entries());
            if let Some(state) = ready.hs() {
                self.journal.save_state(state)?;
            }
            self.send(ready.take_persisted_messages());
            let mut light = self.node.advance(ready);
            self.send(light.take_messages());
            committed.extend(light.take_committed_entries());
            self.node.advance_apply();
        }
        Ok(committed)
    }

    /// Lets each snapshot waiting to be sent go, once `fill` has added to its data what the caller
    /// keeps outside the journal.
    pub(crate) fn fill_snapshots(
        &mut self,
        mut fill: impl FnMut(&mut Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        for mut message in mem::take(&mut self.snapshots) {
            let snapshot = message.snapshot.as_mut();
            fill(&mut snapshot.expect("a snapshot message carries one").data)?;
            self.outbox.push(message);
        }
        Ok(())
    }

    fn send(&mut self, messages: Vec<Message>) {
        for message in messages {
            if message.msg_type() == MessageType::MsgSnapshot {
                self.snapshots.push(message);
            } else {
                self.outbox.push(message);
            }
        }
    }

    /// The committed entries after the snapshot.
    pub(crate) fn committed_entries(&self) -> Result<Vec<Entry>> {
        let log = self.node.store();
        let context = GetEntriesContext::empty(false);
        Ok(log.entries(log.first(), self.commit_index() + 1, None, context)?)
    }

    /// The snapshot the log starts from: the last entry it covers, and the state through it.
    pub(crate) fn snapshot(&self) -> (u64, &[u8]) {
        let snapshot = &self.node.store().snapshot;
        (snapshot.get_metadata().index, &snapshot.data)
    }

    /// Whether the log has grown enough since its snapshot to take another.
    pub(crate) fn wants_snapshot(&self) -> bool {
        self.journal.wants_compaction()
    }

    /// Replaces the entries through `index`, which has committed, with `state`: what they built.
    pub(crate) fn compact(&mut self, index: u64, state: Vec<u8>) -> Result<()> {
        let log = self.node.store();
        let snapshot = Snapshot {
            data: state,
            metadata: Some(SnapshotMetadata {
                conf_state: Some(log.state.conf_state.clone()),
                index,
                term: log.term(index)?,
            }),
        };
        self.journal.compact(&snapshot)?;
        self.node.mut_store().compact(snapshot);
        Ok(())
    }
}

/// The log as raft-rs reads it: the snapshot it starts from and the entries after it, as the
/// journal holds them.
struct Log {
    /// As the journal held it when the replica opened, which is the only time raft-rs reads it.
    state: RaftState,
    snapshot: Snapshot,
    entries: Vec<Entry>,
}

impl Log {
    /// The first entry after the snapshot.
    fn first(&self) -> u64 {
        self.snapshot.get_metadata().index + 1
    }

    /// Where entry `index` is, or would go, in `entries`.
    fn position(&self, index: u64) -> usize {
        let position = index.checked_sub(self.first());
        let position = position.and_then(|position| usize::try_from(position).ok());
        position.expect("raft-rs asks only for entries after the snapshot")
    }

    fn append(&mut self, entries: &[Entry]) {
        if let Some(first) = entries.first() {
            self.entries.truncate(self.position(first.index));
            self.entries.extend_from_slice(entries);
        }
    }

    fn compact(&mut self, snapshot: Snapshot) {
        let covered = self.position(snapshot.get_metadata().index + 1);
        self.entries.drain(..covered);
        self.snapshot = snapshot;
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.entries.clear();
        self.snapshot = snapshot;
    }
}

impl Storage for Log {
    fn initial_state(&self) -> raft::Result<RaftState> {
        Ok(self.state.clone())
    }

    fn entries(
        &self,
        low: u64,
        high: u64,
        max_size: impl Into<Option<u64>>,
        _: GetEntriesContext,
    ) -> raft::Result<Vec<Entry>> {
        if low < self.first() {
            return Err(raft::Error::Store(StorageError::Compacted));
        }
        let mut entries = self.entries[self.position(low)..self.position(high)].to_vec();
        raft::util::limit_size(&mut entries, max_size.into());
        Ok(entries)
    }

    fn term(&self, index: u64) -> raft::Result<u64> {
        let covered = self.snapshot.get_metadata();
        if index == covered.index {
            return Ok(covered.term);
        }
        if index < covered.index {
            return Err(raft::Error::Store(StorageError::Compacted));
        }
        let entry = self.entries.get(self.position(index));
        entry
            .map(|entry| entry.term)
            .ok_or(raft::Error::Store(StorageError::Unavailable))
    }

    fn first_index(&self) -> raft::Result<u64> {
        Ok(self.first())
    }

    fn last_index(&self) -> raft::Result<u64> {
        Ok(self.snapshot.get_metadata().index + self.entries.len() as u64)
    }

    fn snapshot(&self, request_index: u64, _: u64) -> raft::Result<Snapshot> {
        if self.snapshot.get_metadata().index < request_index {
            return Err(raft::Error::Store(
                StorageError::SnapshotTemporarilyUnavailable,
            ));
        }
        Ok(self.snapshot.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use rand_chacha::ChaCha20Rng;
    use rand_chacha::rand_core::{Rng, SeedableRng};

    use super::*;

    const MEMBERS: [u64; 3] = [1, 2, 3];

    #[test]
    fn random_faults_never_change_a_committed_entry() {
        let dir = tempfile::tempdir().unwrap();
        let open = |id: u64| Replica::open(&dir.path().join(id.to_string()), id, &MEMBERS).unwrap();
        let mut nodes: BTreeMap<u64, Replica> = MEMBERS.map(|id| (id, open(id))).into();
        let mut network = Vec::new();
        let mut random = ChaCha20Rng::seed_from_u64(0);
        let mut pick = |n: usize| random.next_u32() as usize % n;
        let mut committed = Vec::new();
        let mut leaders = BTreeMap::new();
        let mut cut = None;

        for step in 0..3_000_u32 {
            let id = MEMBERS[pick(3)];
            let node = nodes.get_mut(&id).unwrap();
            match pick(40) {
                0 => node.campaign().unwrap(),
                1 => node.tick(),
                2..=7 if node.is_leader() => {
                    node.propose(step.to_le_bytes().to_vec()).unwrap();
                }
                // The node crashes and restarts from its journal.
                8 => drop(nodes.insert(id, open(id))),
                // The node snapshots what it has committed, and trims its log behind it.
                9 if node.commit_index() > node.snapshot().0 => {
                    let commit = node.commit_index();
                    let state = built(&committed[..usize::try_from(commit).unwrap()]);
                    node.compact(commit, state).unwrap();
                }
                // A node is cut off from the others for a while, or rejoins them.
                10 => cut = if cut.is_some() { None } else { Some(id) },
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
            advance(&mut nodes, &mut network);
            check(&nodes, &mut committed, &mut leaders);
        }
        assert!(
            committed.len() > 50,
            "only {} entries committed",
            committed.len()
        );

        // Once the faults stop, a leader brings every node up to date.
        while !nodes.values().any(Replica::is_leader) {
            for id in MEMBERS {
                nodes.get_mut(&id).unwrap().campaign().unwrap();
                deliver_all(&mut nodes, &mut network);
            }
        }
        let leader = nodes.values_mut().find(|node| node.is_leader()).unwrap();
        leader.tick();
        leader.propose(b"last".to_vec()).unwrap();
        deliver_all(&mut nodes, &mut network);
        check(&nodes, &mut committed, &mut leaders);
        for node in nodes.values() {
            let covered = usize::try_from(node.snapshot().0).unwrap();
            assert_eq!(node.node.raft.raft_log.all_entries(), committed[covered..]);
        }
    }

    /// What a stand-in for the runtime builds from `entries`: their data, in order.
    fn built(entries: &[Entry]) -> Vec<u8> {
        entries
            .iter()
            .flat_map(|entry| entry.data.clone())
            .collect()
    }

    fn advance(nodes: &mut BTreeMap<u64, Replica>, network: &mut Vec<Message>) {
        for node in nodes.values_mut() {
            node.advance().unwrap();
            node.fill_snapshots(|_| Ok(())).unwrap();
            network.extend(node.take_messages());
        }
    }

    fn deliver_all(nodes: &mut BTreeMap<u64, Replica>, network: &mut Vec<Message>) {
        advance(nodes, network);
        while let Some(message) = network.pop() {
            nodes
                .get_mut(&message.to)
                .unwrap()
                .receive(message)
                .unwrap();
            advance(nodes, network);
        }
    }

    /// Raft's safety rules: one leader per term, agreement on every committed entry, and a
    /// majority holding each one, in its log or in a snapshot of what it built.
    fn check(
        nodes: &BTreeMap<u64, Replica>,
        committed: &mut Vec<Entry>,
        leaders: &mut BTreeMap<u64, u64>,
    ) {
        let mut logs = Vec::new();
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
            let log = raft.raft_log.all_entries();
            let commit = usize::try_from(node.commit_index()).unwrap();
            let known = &log[..commit - covered];
            let shared = commit.min(committed.len());
            let disagrees = known[..shared - covered] != committed[covered..shared];
            assert!(!disagrees, "node {id} disagrees");
            if commit > committed.len() {
                committed.extend_from_slice(&known[committed.len() - covered..]);
            }
            logs.push((covered, log));
        }
        for (i, entry) in committed.iter().enumerate() {
            let holders = logs
                .iter()
                .filter(|(covered, log)| i < *covered || log.get(i - covered) == Some(entry));
            assert!(holders.count() >= 2, "entry {} is on too few nodes", i + 1);
        }
    }
}
