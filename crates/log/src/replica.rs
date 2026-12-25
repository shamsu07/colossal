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
//! keeps. A leader sends a follower its snapshot in place of entries it no longer holds,
//! as etcd and TiKV do, once the caller has added what it keeps outside the journal.
//!
//! Groups elect their own leaders, as etcd and TiKV run Raft. Pre-vote keeps a node that
//! can't win from disrupting a leader, and check-quorum makes a leader cut off from its majority
//! step down. Elections time out after 10 to 20 ticks, ten times the heartbeat, as etcd suggests.
//!
//! raft-rs draws each election timeout from the thread's random generator, which nothing can seed.
//! The replica draws them again from a stream per node and partition, so that a simulated run is
//! the same every time its seed runs, without aligning all the groups' elections.

use std::collections::{BTreeMap, VecDeque};
use std::{fmt, mem};

use raft::eraftpb::{
    ConfState, Entry, HardState, Message, MessageType, Snapshot, SnapshotMetadata,
};
use raft::{
    Config, GetEntriesContext, RaftState, RawNode, ReadOnlyOption, SnapshotStatus, StateRole,
    Storage,
};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use slog::{Discard, Logger, o};

pub use self::log::Covered;
use self::log::Log;
use crate::journal::{Saved, Write};
use crate::{Error, Result};

mod log;

const ELECTION_TICKS: usize = 10;
/// How many appends a peer may leave unanswered, of 1 MiB or one larger entry each. raft-rs allows
/// 256 by default, more than a connection buffers or a follower takes while its disk is busy
/// (`READ_AHEAD` in `node::server`), and an append lost there costs a heartbeat and a round trip.
const WINDOW: usize = 16;
/// How much a leader keeps in memory for a follower that is being sent a snapshot. A partition that
/// logs more than this meanwhile sends another.
const MAX_TRIMMED: usize = 256 << 20;

/// The exact boundary handed to the journal. Later Ready records can arrive
/// before the disk reports success, including a replacement snapshot.
struct Submitted {
    number: Option<u64>,
    replies: Vec<Message>,
    snapshot: bool,
    start: u64,
}

/// What came of adding the caller's part to a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filled {
    Whole,
    /// It is more than one message may hold, so it isn't sent.
    TooLarge,
}

pub struct Replica {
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
    /// The followers that were sent a snapshot and lack entries trimmed since, each with the last
    /// entry that it has or that its snapshot covers.
    recovering: BTreeMap<u64, u64>,
    random: ChaCha20Rng,
    /// raft-rs draws a new timeout whenever its term or role changes, so the replica does too.
    drawn: Option<(u64, StateRole)>,
    successor: Option<Successor>,
}

/// The peer that is to lead, if it has the entries through `index` before `ticks` run out.
struct Successor {
    id: u64,
    index: u64,
    ticks: usize,
}

impl Replica {
    /// Node `id` of the group `members`, with what the journal holds of its log.
    pub fn new(saved: Saved, id: u64, members: &[u64], group: u64) -> Result<Self> {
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
        let members = ConfState::from((members.to_vec(), Vec::new()));
        let storage = Log::new(RaftState::new(state, members), snapshot, entries);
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
            recovering: BTreeMap::new(),
            random,
            drawn: None,
            successor: None,
        })
    }

    pub fn leader(&self) -> Option<u64> {
        let leader = self.node.raft.leader_id;
        (leader != raft::INVALID_ID).then_some(leader)
    }

    pub fn term(&self) -> u64 {
        self.node.raft.term
    }

    pub fn is_leader(&self) -> bool {
        self.node.raft.state == StateRole::Leader
    }

    /// Leads, and has committed an entry of its own term, so its log holds everything earlier
    /// leaders committed.
    pub fn can_serve(&self) -> bool {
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
    pub fn read_index(&mut self, token: u64) {
        self.node.read_index(token.to_le_bytes().to_vec());
    }

    pub fn confirmed_read(&self) -> u64 {
        self.confirmed
    }

    /// Starts an election at once, skipping pre-vote and the followers' leases as a leadership
    /// transfer does, for a caller that chooses the leader. A candidate ignores it, as does a
    /// replica restoring a snapshot.
    pub fn campaign(&mut self) -> Result<()> {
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

    /// Has a leader hand its lead to `peer` by leader transfer, once `peer` answers and has
    /// all that the log holds now. A transfer holds up proposals until `peer` has the rest too, and
    /// raft-rs gives up on it after an election timeout. So a `peer` that takes longer than that to
    /// catch up is left alone.
    pub fn hand_over(&mut self, peer: u64) {
        self.successor = Some(Successor {
            id: peer,
            index: self.node.raft.raft_log.last_index(),
            ticks: ELECTION_TICKS,
        });
    }

    /// Whether raft-rs drops proposals because the lead is on its way to a peer.
    pub fn is_handing_over(&self) -> bool {
        self.node.raft.lead_transferee.is_some()
    }

    fn try_hand_over(&mut self) {
        let Some(mut successor) = self.successor.take() else {
            return;
        };
        let peer = self.node.raft.prs().get(successor.id);
        // Check-quorum clears `recent_active` every election timeout, so one look isn't enough.
        let is_ready =
            peer.is_some_and(|peer| peer.recent_active && peer.matched >= successor.index);
        if self.is_leader() && is_ready {
            self.node.transfer_leader(successor.id);
        } else if successor.ticks > 0 {
            successor.ticks -= 1;
            self.successor = Some(successor);
        }
    }

    /// Advances the clock, except while restoring a snapshot.
    pub fn tick(&mut self) {
        if self.restoring {
            return;
        }
        self.draw_timeout();
        self.node.tick();
        self.draw_timeout();
        self.try_hand_over();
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
    pub fn propose(&mut self, records: Vec<u8>) -> Result<u64> {
        self.node.propose(Vec::new(), records)?;
        Ok(self.node.raft.raft_log.last_index())
    }

    /// Steps `message`, which is dropped while restoring a snapshot.
    pub fn receive(&mut self, message: Message) -> Result<()> {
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

    pub fn take_messages(&mut self, streaming: bool) -> Vec<Message> {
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

    pub fn snapshot_sent(&mut self, peer: u64, term: u64, success: bool) {
        if self.is_leader() && self.term() == term {
            let status = if success {
                SnapshotStatus::Finish
            } else {
                self.recovering.remove(&peer);
                SnapshotStatus::Failure
            };
            self.node.report_snapshot(peer, status);
        }
    }

    /// Runs raft-rs's ready loop and returns the newly committed entries that are durable here,
    /// oldest first.
    pub fn advance(&mut self) -> Vec<Entry> {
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
    pub fn take_writes(&mut self) -> Vec<Write> {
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

    pub fn queued_for_disk(&self) -> bool {
        !self.writes.is_empty() || !self.held.is_empty()
    }

    /// The oldest batch that [`Replica::take_writes`] returned is durable.
    pub fn persisted(&mut self) {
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
    pub fn fill_snapshots<E>(
        &mut self,
        mut fill: impl FnMut(&mut Vec<u8>) -> Result<Filled, E>,
    ) -> Result<(), E> {
        for mut message in mem::take(&mut self.snapshots) {
            let snapshot = message.snapshot.as_mut();
            match fill(&mut snapshot.expect("a snapshot message carries one").data)? {
                Filled::Whole => self.outbox.push(message),
                Filled::TooLarge => {
                    // The local store is still valid. Never send an incomplete image or
                    // stop the rest of the group because a follower cannot catch up.
                    eprintln!(
                        "snapshot for peer {} exceeds the transfer limit",
                        message.to
                    );
                    self.recovering.remove(&message.to);
                    self.node
                        .report_snapshot(message.to, SnapshotStatus::Failure);
                }
            }
        }
        Ok(())
    }

    fn send(&mut self, messages: Vec<Message>) {
        for message in messages {
            if message.msg_type() == MessageType::MsgSnapshot {
                let covered = message.get_snapshot().get_metadata().index;
                self.recovering.insert(message.to, covered);
                self.snapshots.push(message);
                continue;
            }
            // A node that was stopped finds many heartbeats waiting, and the leader would send it
            // the entries that it lacks again for each answer. The last answer covers the others.
            let answer = MessageType::MsgHeartbeatResponse;
            if message.msg_type() == answer {
                self.outbox
                    .retain(|it| it.msg_type() != answer || it.to != message.to);
            }
            self.outbox.push(message);
        }
    }

    pub fn restoring(&self) -> bool {
        self.restoring
    }

    /// The last committed entry that [`Replica::advance`] has handed out. A node may learn that
    /// entries have committed before they are durable here, so this can trail the commit index.
    pub fn applied(&self) -> u64 {
        self.node.raft.raft_log.applied
    }

    /// The entries after the snapshot that [`Replica::advance`] has handed out.
    pub fn committed_entries(&self) -> Result<Vec<Entry>> {
        let log = self.node.store();
        let context = GetEntriesContext::empty(false);
        let high = log.first().max(self.applied() + 1);
        Ok(log.entries(log.first(), high, None, context)?)
    }

    /// The snapshot the log starts from: the last entry it covers, and the state through it.
    pub fn snapshot(&self) -> (u64, &[u8]) {
        let snapshot = &self.node.store().snapshot;
        (snapshot.get_metadata().index, &snapshot.data)
    }

    /// The last entry covered by the snapshot that the log would start from after a crash.
    pub fn durable_start(&self) -> u64 {
        self.start
    }

    /// Whether the entries after the snapshot have outgrown it, so that taking another is worth
    /// its cost.
    pub fn wants_snapshot(&self, floor: usize) -> bool {
        let log = self.node.store();
        log.bytes >= log.snapshot.data.len().max(floor)
    }

    pub fn log_bytes(&self) -> usize {
        self.node.store().bytes
    }

    /// The entries that a snapshot through `index` covers, which this replica has applied. raft-rs
    /// may read entries after what it has applied again. Compacting then trims them.
    pub fn cover(&mut self, index: u64) -> Covered {
        let unneeded = self.unneeded();
        self.node.mut_store().cover(index, unneeded)
    }

    /// The last of the trimmed entries that every follower has. The copy of a large partition takes
    /// longer than the log does to outgrow its snapshot. Without what compactions trim meanwhile, a
    /// follower would need another copy, and never catch up.
    fn unneeded(&mut self) -> u64 {
        let leads = self.is_leader();
        let log = self.node.store();
        let start = log.first() - 1;
        let peers = self.node.raft.prs();
        self.recovering.retain(|&id, reached| {
            let matched = peers.get(id).map_or(0, |peer| peer.matched);
            *reached = matched.max(*reached);
            leads && *reached >= log.freed.0 && matched < start
        });
        if log.trimmed_bytes >= MAX_TRIMMED {
            return start;
        }
        self.recovering.values().copied().min().unwrap_or(start)
    }

    /// Replaces the entries through `index`, the last ones covered, with `state`: what they built.
    pub fn compact(&mut self, index: u64, state: Vec<u8>) -> Result<()> {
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

impl fmt::Debug for Replica {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Replica")
            .field("id", &self.node.raft.id)
            .field("term", &self.term())
            .field("role", &self.node.raft.state)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod persistence_tests;

#[cfg(test)]
mod tests;
