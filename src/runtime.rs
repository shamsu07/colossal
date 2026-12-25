//! One node's share of a partition: its replica of the partition's journal, and the agents applied
//! from it.
//!
//! The runtime runs no agent code. On the serving leader it hands agents' steps out as jobs, and
//! journals a step when the caller brings back a worker's answer, so Raft never waits on an agent.
//! TiKV keeps applying apart from its Raft loop, and Restate's log never waits on a handler, for the
//! same reason.
//!
//! The leader applies what it journals before it commits, so its state is that of the log only
//! while nothing is left unproposed: it snapshots only then, and saves the snapshot only once the
//! entries it covers have committed and are durable here.
//!
//! Agents' state lives in the partition's store, which holds only what has committed: the leader
//! keeps what its steps wrote in memory until their entries commit, and steps read it from there
//! meanwhile. Snapshots leave the agents' state to the store, which is synced before the journal
//! is trimmed behind one, except that a snapshot sent to a follower carries the store's state.
//!
//! This file opens a runtime, passes Raft its messages and hands the caller what to write to disk.
//! Only the serving leader uses `admission` and `steps`, while every replica runs `apply` on
//! committed records.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::{fmt, mem};

use colossal_log::{Archive, Covered, Journal, Replica, Saved, Write};
use raft::eraftpb::{Message, MessageType};

use crate::agent::{Agent, AgentId, Call, State, Template, TenantId};
use crate::partition::{Channels, Mail, Partition};
use crate::record::{AgentRecord, Batch};
use crate::store::{self, Stage, Store, Unsynced};
use crate::{Error, Result};

mod admission;
mod apply;
mod claims;
mod ready;
mod replay;
mod requests;
mod steps;

use ready::Ready;
pub use replay::{Divergence, Replay, Settlement, replay};
use requests::{Recent, Requests};

// Every partition has its own allowance. Leave room for at least one maximum
// result and one incoming letter even when client traffic saturates admission.
const MAX_QUEUE: usize = 64 << 20;
const MAX_HISTORIES: usize = 64 << 20;
const MAX_RESULTS: usize = 32 << 20;
const MAX_GRANTS: usize = 100_000;
/// The bytes that may wait for the disk: in entries until they commit, and in the log while a
/// checkpoint holds up its trimming.
const MAX_PENDING: usize = 64 << 20;
const MAX_JOBS: usize = 16;
const MAX_JOB_BYTES: usize = 128 << 20;
// A single step appends its result, outputs, routed messages and bindings together.
// Each payload is at most 8 MiB. Leave space for 4,096 routing envelopes as well.
const SPLIT_AT: usize = 32 << 20;

/// The byte budget for a tenant's queued input and held mail on this partition.
const MAX_BACKLOG: usize = 16 << 20;
const MAX_TEMPLATE: usize = 16 << 20;
/// What one external call may return.
const MAX_RESULT: usize = 8 << 20;
/// Small enough to need no room, so that a failure never has to wait for any.
const MAX_REASON: usize = 1 << 10;

#[derive(Default)]
struct Usage {
    queued: usize,
    histories: usize,
    results: usize,
    grants: usize,
    /// Sealed entries until committed, in addition to the current batch.
    pending: usize,
    jobs: usize,
    job_bytes: usize,
}

/// One node of the Raft group that holds a partition: its replica of the journal and the agents
/// applied from it.
pub struct Runtime {
    partition: Partition,
    replica: Replica,
    /// Shared-journal groups amortize store and archive syncs over a larger batch.
    compaction_floor: usize,
    /// Lent to the node's writer threads while a leader's store takes its place.
    store: Option<Box<Store>>,
    /// A checkpoint takes it along, so there is one checkpoint at a time.
    archive: Option<Archive>,
    /// Bounded by the TCP read-ahead budget for this partition.
    deferred: Vec<Message>,
    /// TCP transfers the store separately. Embedded callers take a self-contained message.
    streaming: bool,
    /// The next journal sync makes this staged checkpoint authoritative.
    pending_install: Option<(u64, Box<Stage>)>,
    agents: HashMap<AgentId, Agent>,
    bindings: BTreeMap<AgentId, (TenantId, [u8; 32])>,
    /// Records for agents not added yet.
    parked: HashMap<AgentId, Vec<AgentRecord>>,
    channels: Channels,
    requests: Requests,
    /// The last entry the agents reflect. On the serving leader it may not be committed yet.
    applied: u64,
    serving: bool,
    /// The leader's next entry.
    batch: Batch,
    sealed: Vec<(Vec<u8>, Vec<Release>)>,
    usage: Usage,
    /// What the next entry releases once it commits.
    unproposed: Vec<Release>,
    ready: Ready,
    /// What each tenant's agents have waiting in their queues, as [`Event::footprint`] counts it.
    backlog: HashMap<TenantId, usize>,
    /// Ordered by log index. A retry can add a receipt at the same index.
    waiting: VecDeque<(u64, Release)>,
    released: Vec<Call>,
    mail: Vec<Mail>,
    receipts: Vec<Receipt>,
    /// A snapshot of the state through the entry at its index, saved once the replica has applied
    /// that entry.
    unsaved: Option<(u64, Batch, Recent)>,
    /// For the caller to sync and give back (see [`Runtime::take_checkpoint`]).
    checkpoint: Option<Checkpoint>,
    /// What the leader's steps wrote that the store won't hold until their entries commit: each
    /// agent's latest values, and how many entries they come from.
    unstored: HashMap<AgentId, (usize, State)>,
    /// What committed entries wrote, for the store at the end of the change. Only committed
    /// records write here: the leader's own steps go through `unstored`.
    unwritten: Vec<(AgentId, State)>,
    /// Set while a change may write the journal, and left set if it fails.
    stopped: bool,
    /// The journal, for a runtime on its own. A node's runtimes share the node's.
    journal: Option<Journal>,
}

/// What must be durable before the log is trimmed. The partition goes on while it is synced.
pub(crate) struct Checkpoint {
    /// The last entry covered by the snapshot that the durable log started from.
    start: u64,
    index: u64,
    snapshot: Batch,
    /// The retry window, which `sync` moves to the snapshot.
    requests: Recent,
    covered: Covered,
    store: Unsynced,
    archive: Archive,
}

impl Checkpoint {
    pub(crate) fn sync(&mut self) -> Result<()> {
        for request in mem::take(&mut self.requests).iter() {
            self.snapshot
                .append_request(request.id, request.digest, request.handle);
        }
        self.store
            .sync(self.start, self.index, self.snapshot.as_bytes())?;
        self.covered.unused.clear();
        Ok(self.archive.append(&self.covered.entries)?)
    }
}

/// A store that a leader sent, to take the live one's place. The partition can't apply entries
/// until it has.
pub(crate) struct Install {
    index: u64,
    store: Box<Store>,
    stage: Option<(Box<Stage>, Vec<u8>)>,
}

impl Install {
    /// The new store must be recoverable before the journal's frame reaches disk.
    pub(crate) fn prepare(&mut self) -> Result<()> {
        let (stage, snapshot) = self.stage.take().expect("prepared once");
        stage.prepare(self.index, &snapshot)
    }

    /// Only a durable BASE can select a new live store.
    pub(crate) fn activate(&mut self) -> Result<()> {
        self.store.activate(self.index)
    }
}

impl Runtime {
    /// Opens node `node` of the group `members` that holds `partition`, with its journal at
    /// `path` and its store beside it, at `path` with the extension `store`. Recorded agents come
    /// back as they are added again. Each change returns once what it journaled is durable.
    pub fn open(path: &Path, partition: Partition, node: u64, members: &[u64]) -> Result<Self> {
        let (journal, mut saved) =
            Journal::open_partition(path, node, partition.depth, partition.prefix, members)?;
        let saved = saved.remove(&partition.prefix).unwrap_or_default();
        let store = path.with_extension("store");
        let mut runtime = Self::with_log(saved, &store, partition, node, members, &journal)?;
        runtime.compaction_floor = 64 << 10;
        runtime.journal = Some(journal);
        Ok(runtime)
    }

    /// A runtime that shares a node's journal, which holds `saved` of its log. Its changes leave
    /// what they journal for the node to take (see [`Runtime::take_writes`]).
    #[expect(clippy::too_many_arguments, reason = "step 3 replaces this")]
    pub(crate) fn with_log(
        mut saved: Saved,
        store: &Path,
        partition: Partition,
        node: u64,
        members: &[u64],
        journal: &Journal,
    ) -> Result<Self> {
        let (minimum, maximum) = journal.store_range(partition.prefix);
        store::recover(store, journal.id(), partition.prefix, minimum)?;
        let store = Store::open(store, journal.id(), partition.prefix, minimum, maximum)?;
        if saved.stored {
            saved.snapshot.data = store.snapshot(saved.snapshot.get_metadata().index)?;
        }
        Ok(Self {
            partition,
            replica: Replica::new(saved, node, members, partition.prefix)?,
            compaction_floor: 1 << 20,
            store: Some(Box::new(store)),
            archive: Some(journal.archive(partition.prefix)),
            deferred: Vec::new(),
            streaming: false,
            pending_install: None,
            bindings: BTreeMap::new(),
            agents: HashMap::new(),
            parked: HashMap::new(),
            channels: Channels::new(partition),
            requests: Requests::default(),
            applied: 0,
            serving: false,
            batch: Batch::default(),
            sealed: Vec::new(),
            usage: Usage::default(),
            unproposed: Vec::new(),
            ready: Ready::default(),
            backlog: HashMap::new(),
            waiting: VecDeque::new(),
            released: Vec::new(),
            mail: Vec::new(),
            receipts: Vec::new(),
            unsaved: None,
            checkpoint: None,
            unstored: HashMap::new(),
            unwritten: Vec::new(),
            stopped: false,
            journal: None,
        })
    }

    /// Bounds the archive, which a checkpoint may have taken along.
    pub(crate) fn keep_history(&mut self, bytes: u64) {
        let lent = self.checkpoint.as_mut().map(|it| &mut it.archive);
        if let Some(archive) = self.archive.as_mut().or(lent) {
            archive.set_bound(bytes);
        }
    }

    /// Adds agent `id`, whose code `tenant` wrote. Every node must add the same agents, with the
    /// same tenants and templates.
    ///
    /// A serving replica reissues a pending call unless it has a response or is paused
    /// for reconciliation.
    pub fn add(&mut self, id: AgentId, tenant: TenantId, template: &Template) -> Result<()> {
        if !self.partition.holds(id) {
            return Err(Error::WrongPartition);
        }
        if template.wasm().len() > MAX_TEMPLATE {
            return Err(Error::Unsupported("templates over 16 MiB"));
        }
        if let Some(&expected) = self.bindings.get(&id)
            && expected != (tenant, template.revision())
        {
            return Err(Error::Revision(id));
        }
        if self.agents.contains_key(&id) {
            return Err(Error::AgentExists(id));
        }
        self.change(|runtime| {
            let agent = Agent::new(id, tenant, template.clone());
            runtime.agents.insert(id, agent);
            for record in runtime.parked.remove(&id).unwrap_or_default() {
                runtime.usage.queued -= apply::parked_bytes(&record);
                if matches!(record, AgentRecord::Grant { .. }) {
                    runtime.usage.grants -= 1;
                }
                runtime.apply_to(id, record);
            }
            if runtime.serving {
                runtime.released.extend(runtime.agents[&id].releasable());
                runtime.wake(id);
            }
            runtime.flush()
        })
    }

    /// Campaigns to lead at once, for a caller that chooses the leader; groups also elect leaders on
    /// their own as their clocks run. The node serves once it wins and commits an entry of its own
    /// term.
    pub fn campaign(&mut self) -> Result<()> {
        self.change(|node| {
            node.replica.campaign()?;
            node.catch_up()
        })
    }

    /// See [`Replica::hand_over`]. Only a [`Node`](crate::Node) moves leaders: whoever drives a
    /// runtime on its own chooses one with [`Runtime::campaign`].
    pub(crate) fn hand_over(&mut self, node: u64) {
        self.replica.hand_over(node);
    }

    /// Advances the leader's clock, which sends heartbeats. Call it regularly on every node.
    pub fn tick(&mut self) -> Result<()> {
        self.change(|node| {
            node.replica.tick();
            node.catch_up()
        })
    }

    pub fn receive(&mut self, message: Message) -> Result<()> {
        self.change(|node| {
            if node.store.is_none() {
                node.deferred.push(message);
                return Ok(());
            }
            // The leader sends it again.
            if message.msg_type() == MessageType::MsgAppend && node.is_behind() {
                return Ok(());
            }
            node.replica.receive(message)?;
            node.catch_up()
        })
    }

    /// Whether the log has grown too long while a checkpoint syncs. What it holds, and what the
    /// store has yet to flush, stay in memory until then.
    fn is_behind(&self) -> bool {
        self.archive.is_none() && self.replica.log_bytes() >= MAX_PENDING
    }

    /// Messages for the caller to deliver to other nodes.
    pub fn take_messages(&mut self) -> Vec<Message> {
        if self.stopped {
            return Vec::new();
        }
        self.replica.take_messages(self.streaming)
    }

    pub(crate) fn stream_snapshots(&mut self) {
        self.streaming = true;
    }

    pub(crate) fn installing_snapshot(&self) -> bool {
        self.replica.restoring()
    }

    pub(crate) fn store(&self) -> Option<&Store> {
        self.store.as_deref()
    }

    pub(crate) fn store_mut(&mut self) -> Option<&mut Store> {
        self.store.as_deref_mut()
    }

    /// A new leader may need a snapshot to commit the first entry of its term.
    pub(crate) fn leads(&self, term: u64) -> bool {
        !self.stopped && self.replica.is_leader() && self.term() == term
    }

    pub(crate) fn snapshot_sent(&mut self, peer: u64, term: u64, success: bool) {
        self.replica.snapshot_sent(peer, term, success);
    }

    /// Only a fresh snapshot that Raft actually installs may replace the store.
    /// A stale snapshot can still trigger an ordinary Raft response.
    pub(crate) fn receive_staged(&mut self, message: Message, stage: Stage) -> Result<()> {
        self.change(|runtime| {
            if runtime.store.is_none() || runtime.replica.restoring() {
                return Ok(());
            }
            let index = message.get_snapshot().get_metadata().index;
            runtime.replica.receive(message)?;
            runtime.catch_up()?;
            if runtime.replica.restoring() {
                assert_eq!(runtime.replica.snapshot().0, index);
                runtime.pending_install = Some((index, Box::new(stage)));
            }
            Ok(())
        })
    }

    /// Only the serving leader takes input and runs agents. Elsewhere they fail with
    /// [`Error::NotServing`].
    pub fn is_serving(&self) -> bool {
        !self.stopped && self.serving
    }

    /// When agent `id`'s open invocation began.
    pub(crate) fn began(&self, id: AgentId) -> Option<i64> {
        Some(self.agents.get(&id)?.steps().first()?.time)
    }

    /// How many bytes the histories of open invocations may still grow by.
    pub(crate) fn history_room(&self) -> usize {
        MAX_HISTORIES.saturating_sub(self.usage.histories)
    }

    /// The node that leads this partition's group, as far as this node knows.
    pub fn leader(&self) -> Option<u64> {
        self.replica.leader()
    }

    pub(crate) fn term(&self) -> u64 {
        self.replica.term()
    }

    pub(crate) fn read_index(&mut self, token: u64) {
        self.replica.read_index(token);
    }

    pub(crate) fn confirmed_read(&self) -> u64 {
        self.replica.confirmed_read()
    }

    /// This replica's committed state. For a quorum-confirmed read use the network client.
    pub fn state(&self, id: AgentId) -> Result<State> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        if !self.agents.contains_key(&id) {
            return Err(Error::NoAgent(id));
        }
        Ok(self.store().ok_or(Error::Busy)?.state(id)?)
    }

    /// Logical bytes charged to this replica's inboxes, parked records and mail.
    pub(crate) fn queued(&self) -> usize {
        self.usage.queued + self.channels.bytes()
    }

    /// The tenant of agent `id`, if it has been added.
    pub(crate) fn tenant(&self, id: AgentId) -> Option<TenantId> {
        self.agents.get(&id).map(Agent::tenant)
    }

    pub(crate) fn queued_for_disk(&self) -> bool {
        self.replica.queued_for_disk()
    }

    /// A checkpoint for the caller to sync and hand to [`Runtime::checkpointed`].
    pub(crate) fn take_checkpoint(&mut self) -> Option<Checkpoint> {
        self.checkpoint.take()
    }

    /// `checkpoint` is durable, so the log can start from it.
    pub(crate) fn checkpointed(&mut self, checkpoint: Checkpoint) -> Result<()> {
        self.archive = Some(checkpoint.archive);
        // A leader's snapshot may have replaced the log meanwhile.
        if checkpoint.index > self.replica.snapshot().0 {
            self.replica
                .compact(checkpoint.index, checkpoint.snapshot.into_bytes())?;
        }
        Ok(())
    }

    /// Finishes a checkpoint that is due, for callers that sync on their own thread.
    pub(crate) fn finish_checkpoint(&mut self) -> Result<()> {
        if let Some(mut checkpoint) = self.take_checkpoint() {
            checkpoint.sync()?;
            self.checkpointed(checkpoint)?;
        }
        Ok(())
    }

    /// The caller may take more before this batch is durable, and must complete them in order.
    ///
    /// Only a group that installs a snapshot lends its store with the batch.
    pub(crate) fn take_writes(&mut self) -> (Vec<Write>, Option<Install>) {
        let mut writes = self.replica.take_writes();
        let mut install = None;
        for write in &mut writes {
            // Without a staged store, the snapshot carries the agents' state itself.
            if let Write::Restore(snapshot) = write
                && let Some((index, stage)) = self.pending_install.take()
            {
                let metadata = snapshot.take_metadata();
                assert_eq!(metadata.index, index);
                let data = mem::take(&mut snapshot.data);
                *write = Write::Install(metadata);
                install = Some(Install {
                    index,
                    store: self.store.take().expect("one snapshot at a time"),
                    stage: Some((stage, data)),
                });
            }
        }
        assert!(
            self.pending_install.is_none(),
            "Raft queued a snapshot before preparing its store"
        );
        (writes, install)
    }

    pub(crate) fn return_store(&mut self, install: Install) {
        assert!(self.store.is_none());
        self.store = Some(install.store);
    }

    /// The oldest batch that [`Runtime::take_writes`] returned is durable. Returns the calls that have committed
    /// since.
    pub(crate) fn persisted(&mut self) -> Result<Vec<Call>> {
        self.change(|runtime| {
            runtime.replica.persisted();
            runtime.catch_up()?;
            if runtime.store.is_none() {
                return Ok(());
            }
            for message in mem::take(&mut runtime.deferred) {
                runtime.replica.receive(message)?;
                runtime.catch_up()?;
            }
            Ok(())
        })?;
        Ok(mem::take(&mut self.released))
    }

    /// Fail-stop: if a change that may write the journal fails, memory may no longer match the
    /// disk, so the node refuses everything until reopened. A runtime on its own makes what the
    /// change journaled durable before it returns.
    fn change<T>(&mut self, change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        self.stopped = true;
        let value = change(self)?;
        if let Some(mut journal) = self.journal.take() {
            let persisted = self.persist(&mut journal);
            self.journal = Some(journal);
            persisted?;
        }
        self.stopped = false;
        Ok(value)
    }

    /// Writes and syncs what the log has to write until catching up leaves nothing more.
    fn persist(&mut self, journal: &mut Journal) -> Result<()> {
        loop {
            self.finish_checkpoint()?;
            let (writes, install) = self.take_writes();
            if writes.is_empty() {
                return Ok(());
            }
            assert!(install.is_none(), "only a node stages stores");
            journal.write(self.partition.prefix, writes)?;
            journal.sync()?;
            self.replica.persisted();
            self.catch_up()?;
        }
    }
}

/// What a committed entry lets go.
enum Release {
    Bytes(usize),
    Call(Call),
    Mail(Mail),
    Receipt(u64),
    /// What one of the leader's steps wrote, for the store.
    Store(AgentId, State),
}

/// What became of the input a node had taken when its caller asked for a receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receipt {
    Committed(u64),
    /// The node lost the lead first, so the input may yet commit under another leader, or never.
    Unknown(u64),
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runtime")
            .field("partition", &self.partition)
            .field("serving", &self.serving)
            .field("applied", &self.applied)
            .field("agents", &self.agents.len())
            .finish_non_exhaustive()
    }
}
