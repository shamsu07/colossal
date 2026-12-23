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
/// How many appends a peer may leave unanswered, of 1 MiB or one larger entry each. raft-rs allows
/// 256 by default, more than a connection buffers or a follower takes while its disk is busy
/// (`READ_AHEAD` in `node::server`), and an append lost there costs a heartbeat and a round trip.
const WINDOW: usize = 16;

/// The exact boundary handed to the journal. Later Ready records can arrive
/// before the disk reports success, including a replacement snapshot.
struct Submitted {
    number: Option<u64>,
    replies: Vec<Message>,
    snapshot: bool,
    start: u64,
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
    /// The batches that the caller is making durable, oldest first.
    submitted: VecDeque<Submitted>,
    /// The last entry covered by the snapshot that the durable log starts from.
    start: u64,
    /// Set while a leader's snapshot has replaced the log but isn't durable yet. raft-rs counts the
    /// snapshot as applied only once it is durable, and an election before then would look for
    /// entries it replaced. So the replica doesn't tick, campaign or take messages meanwhile, as
    /// TiKV doesn't tick a peer with a snapshot pending.
    restoring: bool,
    /// Messages that may go only once the writes before them are durable. A batch takes along those
    /// that wait for it.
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
            stored: _,
        } = saved;
        let start = snapshot.get_metadata().index;
        // The saved commit index can lag, and a snapshot holds only what has committed.
        state.commit = state.commit.max(start);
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
            snapshot,
            trimmed: Arc::default(),
            covered: Arc::default(),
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
            max_inflight_msgs: WINDOW,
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
            submitted: VecDeque::new(),
            start,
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
    /// leaders committed.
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
            // An answer to a heartbeat promises no vote and no entry, so like etcd's raft we don't
            // hold it. A leader steps down when its peers are silent for an election timeout, and a
            // slow disk can take longer than that to sync.
            let (heard, messages) = ready
                .take_persisted_messages()
                .into_iter()
                .partition::<Vec<_>, _>(|m| m.msg_type() == MessageType::MsgHeartbeatResponse);
            self.send(heard);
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

    /// Take one batch. The caller may take more before this one is durable, and must complete them
    /// in order.
    pub(crate) fn take_writes(&mut self) -> Vec<Write> {
        if self.writes.is_empty() {
            return Vec::new();
        }
        if let Some(state) = self.commit.take() {
            self.writes.push(Write::State(state));
        }
        self.submitted.push_back(Submitted {
            number: self.unpersisted,
            replies: mem::take(&mut self.held),
            snapshot: self.restoring,
            start: self.snapshot().0,
        });
        mem::take(&mut self.writes)
    }

    pub(crate) fn queued_for_disk(&self) -> bool {
        !self.writes.is_empty() || !self.held.is_empty()
    }

    /// The oldest batch that [`Replica::take_writes`] returned is durable.
    pub(crate) fn persisted(&mut self) {
        let batch = self
            .submitted
            .pop_front()
            .expect("one completion per journal batch");
        self.start = batch.start;
        if let Some(number) = batch.number {
            self.node.on_persist_ready(number);
        }
        if batch.snapshot {
            // advance_apply() would also apply a snapshot received *after*
            // submission. Only call it for the batch carrying that snapshot.
            self.node.advance_apply();
            self.restoring = false;
        }
        self.send(batch.replies);
        // A later batch has its own barrier, even for a higher term.
        if self.unpersisted == batch.number {
            // Replies to later no-write Ready records share this barrier.
            self.unpersisted = None;
            let held = mem::take(&mut self.held);
            self.send(held);
        }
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

    /// The last entry covered by the snapshot that the log would start from after a crash.
    pub(crate) fn durable_start(&self) -> u64 {
        self.start
    }

    /// Whether the entries after the snapshot have outgrown it, so that taking another is worth
    /// its cost.
    pub(crate) fn wants_snapshot(&self, floor: usize) -> bool {
        let log = self.node.store();
        log.bytes >= log.snapshot.data.len().max(floor)
    }

    pub(crate) fn log_bytes(&self) -> usize {
        self.node.store().bytes
    }

    /// The entries that a snapshot through `index` covers, which this replica has applied. raft-rs
    /// may read entries after what it has applied again. Next come those that the last compaction
    /// trimmed, which the log has no more use for. Freeing them takes milliseconds, so the caller
    /// can do it elsewhere.
    pub(crate) fn cover(&mut self, index: u64) -> [Arc<Vec<Entry>>; 2] {
        let log = self.node.mut_store();
        let rest = log.entries.split_off(log.position(index + 1));
        log.covered = Arc::new(mem::replace(&mut log.entries, rest));
        [log.covered.clone(), mem::take(&mut log.trimmed)]
    }

    /// Replaces the entries through `index`, the last ones covered, with `state`: what they built.
    pub(crate) fn compact(&mut self, index: u64, state: Vec<u8>) -> Result<()> {
        let log = self.node.store();
        let metadata = SnapshotMetadata {
            conf_state: Some(log.state.conf_state.clone()),
            index,
            term: log.term(index)?,
        };
        self.writes.push(Write::Compact(metadata.clone()));
        self.node.mut_store().compact(Snapshot {
            data: state,
            metadata: Some(metadata),
        });
        Ok(())
    }
}

/// The log as raft-rs reads it: the snapshot it starts from and the entries after it, as the
/// journal holds them once the replica's writes are durable.
struct Log {
    /// As the journal held it when the replica opened, which is the only time raft-rs reads it.
    state: RaftState,
    snapshot: Snapshot,
    /// What the last compaction trimmed, until the next one starts. A follower that is behind by less
    /// catches up from these rather than from a copy of the whole store.
    trimmed: Arc<Vec<Entry>>,
    /// The first entries after the snapshot, while a checkpoint shares them.
    covered: Arc<Vec<Entry>>,
    /// The entries after those.
    entries: Vec<Entry>,
    /// What the data of the entries after the snapshot adds up to.
    bytes: usize,
}

impl Log {
    /// The first entry after the snapshot.
    fn first(&self) -> u64 {
        self.snapshot.get_metadata().index + 1
    }

    /// Where entry `index` is, or would go, in `entries`.
    fn position(&self, index: u64) -> usize {
        let position = index.checked_sub(self.first() + self.covered.len() as u64);
        let position = position.and_then(|position| usize::try_from(position).ok());
        position.expect("raft-rs replaces only entries it hasn't applied")
    }

    fn append(&mut self, entries: &[Entry]) {
        if let Some(first) = entries.first() {
            let replaced = self.entries.drain(self.position(first.index)..);
            self.bytes -= replaced.map(|entry| entry.data.len()).sum::<usize>();
            self.bytes += entries.iter().map(|entry| entry.data.len()).sum::<usize>();
            self.entries.extend_from_slice(entries);
        }
    }

    fn compact(&mut self, snapshot: Snapshot) {
        self.trimmed = mem::take(&mut self.covered);
        let trimmed = self.trimmed.iter().map(|entry| entry.data.len());
        self.bytes -= trimmed.sum::<usize>();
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
        let entries = self.trimmed.iter().chain(&*self.covered);
        Ok(entries.chain(&self.entries).skip(position))
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.trimmed = Arc::default();
        self.covered = Arc::default();
        self.entries.clear();
        self.bytes = 0;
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
        let entries = self.covered.len() + self.entries.len();
        Ok(self.snapshot.get_metadata().index + entries as u64)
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
mod persistence_tests;

#[cfg(test)]
mod tests;
