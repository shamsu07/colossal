//! One node's replica of a partition's log, driven by raft-rs.
//!
//! raft-rs does no I/O, and neither does the replica: it queues what raft-rs has ready to write
//! for the caller to make durable, and queues its messages for the caller to deliver, which may
//! lose, repeat or reorder them. The caller writes every group's log to one journal, and syncs
//! once for all of them (see `journal`), so raft-rs persists asynchronously, as TiKV drives it: a
//! follower's messages wait until what came before them is durable, while a leader's go at once,
//! and its own entries count toward a commit only once synced (Raft thesis 10.2.1).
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
//! The replica draws them again from a stream per node and partition, so that a simulated run is
//! the same every time its seed runs, without aligning all the groups' elections.

use std::collections::VecDeque;
use std::mem;
use std::sync::Arc;

use raft::eraftpb::{
    ConfState, Entry, HardState, Message, MessageType, Snapshot, SnapshotMetadata,
};
use raft::{
    Config, GetEntriesContext, RaftState, RawNode, ReadOnlyOption, SnapshotStatus, StateRole,
    Storage, StorageError,
};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use slog::{Discard, Logger, o};

use crate::journal::{Saved, Write};
use crate::{Error, Result};

const ELECTION_TICKS: usize = 10;

/// The exact boundary handed to the journal. Later Ready records can arrive
/// before the disk reports success, including a replacement snapshot.
struct Submitted {
    number: Option<u64>,
    replies: usize,
    snapshot: bool,
}

pub(crate) struct Replica {
    node: RawNode<Log>,
    /// For the caller to make durable.
    writes: Vec<Write>,
    /// A commit-only change can ride the next write. It needn't add a sync of its own.
    commit: Option<HardState>,
    /// Quorum-confirmed (index, read token) pairs waiting for local application.
    reads: VecDeque<(u64, u64)>,
    confirmed: u64,
    /// The last ready whose writes aren't durable yet, if any.
    unpersisted: Option<u64>,
    submitted: Option<Submitted>,
    /// Whether those writes start the log from a leader's snapshot. raft-rs counts the snapshot
    /// applied only once it is durable, and until then an election would read entries before it,
    /// which the log no longer holds. So the replica doesn't tick, campaign or take messages
    /// meanwhile, as TiKV doesn't tick a peer with a snapshot pending.
    restoring: bool,
    /// Messages that may go only once the writes before them are durable.
    held: Vec<Message>,
    outbox: Vec<Message>,
    /// Snapshots to send, held until the caller fills them in.
    snapshots: Vec<Message>,
    random: ChaCha20Rng,
    /// raft-rs draws a new timeout whenever its term or role changes, so the replica does too.
    drawn: Option<(u64, StateRole)>,
}

impl Replica {
    /// Node `id` of the group `members`, with what the journal holds of its log.
    pub(crate) fn new(saved: Saved, id: u64, members: &[u64], group: u64) -> Result<Self> {
        if !members.contains(&id) {
            return Err(Error::NotMember(id));
        }
        let Saved {
            snapshot,
            entries,
            mut state,
        } = saved;
        // The saved commit index can lag, and a snapshot holds only what has committed.
        state.commit = state.commit.max(snapshot.get_metadata().index);
        // A process can die between a complete snapshot/entry and its HardState.
        // A term observed in the durable log is a lower bound on our current term.
        let last_term = entries
            .last()
            .map_or(snapshot.get_metadata().term, |entry| entry.term);
        if last_term > state.term {
            state.term = last_term;
            state.vote = 0;
        }
        let storage = Log {
            state: RaftState::new(state, ConfState::from((members.to_vec(), Vec::new()))),
            bytes: entries.iter().map(|entry| entry.data.len()).sum(),
            snapshot: Arc::new(snapshot),
            trimmed: Arc::default(),
            entries,
        };
        let config = Config {
            id,
            election_tick: ELECTION_TICKS,
            heartbeat_tick: 1,
            pre_vote: true,
            check_quorum: true,
            read_only_option: ReadOnlyOption::Safe,
            max_size_per_msg: 1 << 20,
            ..Config::default()
        };
        let node = RawNode::new(&config, storage, &Logger::root(Discard, o!()))?;
        let mut random = ChaCha20Rng::seed_from_u64(id);
        random.set_stream(group);
        Ok(Self {
            node,
            writes: Vec::new(),
            commit: None,
            reads: VecDeque::new(),
            confirmed: 0,
            unpersisted: None,
            submitted: None,
            restoring: false,
            held: Vec::new(),
            outbox: Vec::new(),
            snapshots: Vec::new(),
            random,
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
        // Two peers can form a quorum before the new leader's disk finishes.
        // Do not resume agents until the current term is applied here too.
        self.is_leader()
            && self.node.raft.commit_to_current_term()
            && self.node.store().term(self.applied()) == Ok(self.term())
    }

    #[cfg(test)]
    pub(crate) fn commit_index(&self) -> u64 {
        self.node.raft.raft_log.committed
    }

    /// Confirms leadership with a quorum for all reads through this token.
    pub(crate) fn read_index(&mut self, token: u64) {
        self.node.read_index(token.to_le_bytes().to_vec());
    }

    pub(crate) fn confirmed_read(&self) -> u64 {
        self.confirmed
    }

    /// Starts an election at once, skipping pre-vote and the followers' leases as a leadership
    /// transfer does: how the controller designates a leader (L3-D1). A candidate ignores it, as
    /// does a replica restoring a snapshot.
    pub(crate) fn campaign(&mut self) -> Result<()> {
        if self.restoring {
            return Ok(());
        }
        let id = self.node.raft.id;
        let mut timeout = Message::default();
        timeout.set_msg_type(MessageType::MsgTimeoutNow);
        timeout.from = id;
        timeout.to = id;
        Ok(self.node.step(timeout)?)
    }

    /// Advances the clock, except while restoring a snapshot.
    pub(crate) fn tick(&mut self) {
        if self.restoring {
            return;
        }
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

    /// Steps `message`, which is dropped while restoring a snapshot.
    pub(crate) fn receive(&mut self, message: Message) -> Result<()> {
        // Only local leaders request read indexes. No peer can supply the result.
        if self.restoring
            || matches!(
                message.msg_type(),
                MessageType::MsgReadIndex | MessageType::MsgReadIndexResp
            )
        {
            return Ok(());
        }
        Ok(self.node.step(message)?)
    }

    pub(crate) fn take_messages(&mut self, streaming: bool) -> Vec<Message> {
        let messages = mem::take(&mut self.outbox);
        if streaming {
            // The server reports completion when it queues the last block.
            return messages;
        }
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

    pub(crate) fn snapshot_sent(&mut self, peer: u64, term: u64, success: bool) {
        if self.is_leader() && self.term() == term {
            let status = if success {
                SnapshotStatus::Finish
            } else {
                SnapshotStatus::Failure
            };
            self.node.report_snapshot(peer, status);
        }
    }

    /// Runs raft-rs's ready loop and returns the newly committed entries that are durable here,
    /// oldest first.
    pub(crate) fn advance(&mut self) -> Vec<Entry> {
        let mut committed = Vec::new();
        while self.node.has_ready() {
            let mut ready = self.node.ready();
            let must_sync = ready.must_sync();
            for read in ready.take_read_states() {
                if let Ok(bytes) = read.request_ctx.as_slice().try_into() {
                    self.reads
                        .push_back((read.index, u64::from_le_bytes(bytes)));
                }
            }
            if !ready.snapshot().is_empty() {
                self.writes.push(Write::Restore(ready.snapshot().clone()));
                self.node.mut_store().restore(ready.snapshot().clone());
                self.restoring = true;
            }
            self.send(ready.take_messages());
            let entries = ready.take_committed_entries();
            let applied = entries.last().map(|entry| entry.index);
            committed.extend(entries);
            if !ready.entries().is_empty() {
                self.node.mut_store().append(ready.entries());
                self.writes.push(Write::Entries(ready.take_entries()));
            }
            if let Some(state) = ready.hs() {
                if must_sync {
                    self.commit = None;
                    self.writes.push(Write::State(state.clone()));
                } else {
                    self.commit = Some(state.clone());
                }
            }
            let number = ready.number();
            let messages = ready.take_persisted_messages();
            self.node.advance_append_async(ready);
            if must_sync {
                self.unpersisted = Some(number);
            }
            if self.unpersisted.is_none() {
                self.node.on_persist_ready(number);
                self.send(messages);
            } else {
                self.held.extend(messages);
            }
            if let Some(index) = applied {
                self.node.advance_apply_to(index);
            }
        }
        let applied = self.applied();
        while let Some((_, token)) = self.reads.pop_front_if(|(index, _)| *index <= applied) {
            self.confirmed = self.confirmed.max(token);
        }
        committed
    }

    /// Take one batch. Advance may keep collecting writes, but the caller must
    /// complete this batch before it takes another one.
    pub(crate) fn take_writes(&mut self) -> Vec<Write> {
        assert!(self.submitted.is_none());
        if self.writes.is_empty() {
            return Vec::new();
        }
        if let Some(state) = self.commit.take() {
            self.writes.push(Write::State(state));
        }
        self.submitted = Some(Submitted {
            number: self.unpersisted,
            replies: self.held.len(),
            snapshot: self.restoring,
        });
        mem::take(&mut self.writes)
    }

    pub(crate) fn installing(&self) -> bool {
        self.submitted.as_ref().is_some_and(|batch| batch.snapshot)
    }

    pub(crate) fn submitted(&self) -> bool {
        self.submitted.is_some()
    }

    pub(crate) fn queued_for_disk(&self) -> bool {
        !self.writes.is_empty()
            || self.held.len() > self.submitted.as_ref().map_or(0, |batch| batch.replies)
    }

    /// A commit-only update normally waits for the next entry. A stopped import
    /// has no next entry, so save Raft's actual hard state after its last sync.
    pub(crate) fn final_commit(&mut self) -> Result<Option<Write>> {
        if self.submitted.is_some() || self.unpersisted.is_some() || !self.writes.is_empty() {
            return Err(Error::Busy);
        }
        Ok(self.commit.take().map(Write::State))
    }

    /// What [`Replica::take_writes`] returned is durable.
    pub(crate) fn persisted(&mut self) {
        let batch = self
            .submitted
            .take()
            .expect("one completion per journal batch");
        if let Some(number) = batch.number {
            self.node.on_persist_ready(number);
        }
        if batch.snapshot {
            // advance_apply() would also apply a snapshot received *after*
            // submission. Only call it for the batch carrying that snapshot.
            self.node.advance_apply();
            self.restoring = false;
        }
        let held = if self.unpersisted == batch.number {
            // Replies to later no-write Ready records share this barrier.
            self.unpersisted = None;
            mem::take(&mut self.held)
        } else {
            // A later batch has its own barrier, even for a higher term.
            self.held.drain(..batch.replies).collect()
        };
        self.send(held);
    }

    /// Lets each snapshot waiting to be sent go, once `fill` has added to its data what the caller
    /// keeps outside the journal.
    pub(crate) fn fill_snapshots(
        &mut self,
        mut fill: impl FnMut(&mut Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        for mut message in mem::take(&mut self.snapshots) {
            let snapshot = message.snapshot.as_mut();
            match fill(&mut snapshot.expect("a snapshot message carries one").data) {
                Ok(()) => self.outbox.push(message),
                Err(Error::Busy) => {
                    // The local store is still valid. Never send an incomplete image or
                    // stop the rest of the group because a follower cannot catch up.
                    eprintln!(
                        "snapshot for peer {} exceeds the transfer limit",
                        message.to
                    );
                    self.node
                        .report_snapshot(message.to, SnapshotStatus::Failure);
                }
                Err(error) => return Err(error),
            }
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

    pub(crate) fn restoring(&self) -> bool {
        self.restoring
    }

    /// The last committed entry that [`Replica::advance`] has handed out. A node may learn that
    /// entries have committed before they are durable here, so this can trail the commit index.
    pub(crate) fn applied(&self) -> u64 {
        self.node.raft.raft_log.applied
    }

    /// The entries after the snapshot that [`Replica::advance`] has handed out.
    pub(crate) fn committed_entries(&self) -> Result<Vec<Entry>> {
        let log = self.node.store();
        let context = GetEntriesContext::empty(false);
        let high = log.first().max(self.applied() + 1);
        Ok(log.entries(log.first(), high, None, context)?)
    }

    /// The snapshot the log starts from: the last entry it covers, and the state through it.
    pub(crate) fn snapshot(&self) -> (u64, &[u8]) {
        let snapshot = &self.node.store().snapshot;
        (snapshot.get_metadata().index, &snapshot.data)
    }

    /// Whether the entries after the snapshot have outgrown it, so that taking another is worth
    /// its cost.
    pub(crate) fn wants_snapshot(&self, floor: usize) -> bool {
        let log = self.node.store();
        log.bytes >= log.snapshot.data.len().max(floor)
    }

    /// Replaces the entries through `index`, which this replica has applied, with `state`: what
    /// they built. raft-rs may read entries after what it has applied again, so they stay.
    pub(crate) fn compact(&mut self, index: u64, state: Vec<u8>) -> Result<()> {
        let log = self.node.store();
        let snapshot = Arc::new(Snapshot {
            data: state,
            metadata: Some(SnapshotMetadata {
                conf_state: Some(log.state.conf_state.clone()),
                index,
                term: log.term(index)?,
            }),
        });
        let log = self.node.mut_store();
        log.compact(snapshot.clone());
        let trimmed = log.trimmed.clone();
        self.writes.push(Write::Compact(snapshot, trimmed));
        Ok(())
    }
}

/// The log as raft-rs reads it: the snapshot it starts from and the entries after it, as the
/// journal holds them once the replica's writes are durable.
struct Log {
    /// As the journal held it when the replica opened, which is the only time raft-rs reads it.
    state: RaftState,
    /// Shared with the journal's writer, since it can be megabytes.
    snapshot: Arc<Snapshot>,
    /// What the last compaction trimmed, shared with the journal's writer. A follower that is
    /// behind by less catches up from these rather than from a copy of the whole store.
    trimmed: Arc<Vec<Entry>>,
    entries: Vec<Entry>,
    /// What the entries' data adds up to.
    bytes: usize,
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
            let replaced = self.entries.drain(self.position(first.index)..);
            self.bytes -= replaced.map(|entry| entry.data.len()).sum::<usize>();
            self.bytes += entries.iter().map(|entry| entry.data.len()).sum::<usize>();
            self.entries.extend_from_slice(entries);
        }
    }

    fn compact(&mut self, snapshot: Arc<Snapshot>) {
        let covered = self.position(snapshot.get_metadata().index + 1);
        let trimmed: Vec<_> = self.entries.drain(..covered).collect();
        self.bytes -= trimmed.iter().map(|entry| entry.data.len()).sum::<usize>();
        self.trimmed = Arc::new(trimmed);
        self.snapshot = snapshot;
    }

    /// The first entry still in memory.
    fn oldest(&self) -> u64 {
        self.trimmed
            .first()
            .map_or(self.first(), |entry| entry.index)
    }

    /// The entries still in memory from `index` on.
    fn from(&self, index: u64) -> raft::Result<impl Iterator<Item = &Entry>> {
        let position = index.checked_sub(self.oldest());
        let position = position.ok_or(raft::Error::Store(StorageError::Compacted))?;
        let position = usize::try_from(position).expect("the log fits in memory");
        Ok(self.trimmed.iter().chain(&self.entries).skip(position))
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.trimmed = Arc::default();
        self.entries.clear();
        self.bytes = 0;
        self.snapshot = Arc::new(snapshot);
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
        let len = usize::try_from(high - low).expect("the log fits in memory");
        // A lagging follower can ask for the entire tail. Clone only the prefix that
        // fits, always including the first entry so a large record can make progress.
        let mut left = max_size.into().unwrap_or(u64::MAX);
        let mut entries = Vec::new();
        for entry in self.from(low)?.take(len) {
            let size = prost::Message::encoded_len(entry) as u64;
            if !entries.is_empty() && size > left {
                break;
            }
            left = left.saturating_sub(size);
            entries.push(entry.clone());
        }
        Ok(entries)
    }

    fn term(&self, index: u64) -> raft::Result<u64> {
        let covered = self.snapshot.get_metadata();
        if index == covered.index {
            return Ok(covered.term);
        }
        let entry = self.from(index)?.next();
        entry
            .map(|entry| entry.term)
            .ok_or(raft::Error::Store(StorageError::Unavailable))
    }

    fn first_index(&self) -> raft::Result<u64> {
        Ok(self.oldest())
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
        Ok(Snapshot::clone(&self.snapshot))
    }
}

#[cfg(test)]
mod persistence_tests;

#[cfg(test)]
mod tests {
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

    /// Node `id`'s replica as its journal in `dir` holds it, and the journal.
    fn open(dir: &Path, id: u64) -> (Replica, Disk) {
        let (journal, mut saved) = Journal::open(&dir.join(id.to_string())).unwrap();
        let saved = saved.remove(&0).unwrap_or_default();
        let covered = usize::try_from(saved.snapshot.get_metadata().index).unwrap();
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
            let (replica, disk) = open(dir.path(), id);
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
                    let (replica, disk) = open(dir.path(), id);
                    nodes.insert(id, replica);
                    disks.insert(id, disk);
                }
                // The node snapshots what it has applied, and trims its log behind it.
                9 if node.applied() > node.snapshot().0 => {
                    let applied = node.applied();
                    let state = built(&committed[..usize::try_from(applied).unwrap()]);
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
            let (replica, disk) = open(dir.path(), id);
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
}
