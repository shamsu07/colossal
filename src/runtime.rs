//! One node's share of a partition: its replica of the partition's journal, and the agents applied
//! from it.
//!
//! The runtime runs no agent code. On the serving leader it hands agents' steps out as jobs, and
//! journals a step when the caller brings back a worker's answer, so Raft never waits on an agent
//! (L1-D7). TiKV keeps applying apart from its Raft loop, and Restate's log never waits on a
//! handler, for the same reason.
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

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::{fmt, mem};

use raft::eraftpb::{Entry, Message};

use crate::agent::{Agent, AgentId, Call, State, Template, TenantId};
use crate::journal::{Archive, Journal, Saved, Write};
use crate::partition::{Channels, Mail, Partition};
use crate::record::{AgentRecord, Batch};
use crate::replica::Replica;
use crate::store::{self, Stage, Store};
use crate::{Error, Result};

mod admission;
mod apply;
mod replay;
mod requests;
mod steps;

pub use replay::{Divergence, Replay, replay};
use requests::Requests;

// Every partition has its own allowance. Leave room for at least one maximum
// result and one incoming letter even when client traffic saturates admission.
const MAX_QUEUE: usize = 64 << 20;
const MAX_HISTORIES: usize = 64 << 20;
const MAX_RESULTS: usize = 32 << 20;
const MAX_GRANTS: usize = 100_000;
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
    /// A checkpoint temporarily lends the store and the archive to the node's writer threads.
    store: Option<Box<Store>>,
    archive: Archive,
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
    /// Agents that may have a step to start.
    ready: BTreeSet<AgentId>,
    last_job: AgentId,
    /// What each tenant's agents have waiting in their queues, as [`Event::footprint`] counts it.
    backlog: HashMap<TenantId, usize>,
    /// Ordered by log index. A retry can add a receipt at the same index.
    waiting: VecDeque<(u64, Release)>,
    released: Vec<Call>,
    mail: Vec<Mail>,
    receipts: Vec<Receipt>,
    /// A snapshot of the state through the entry at its index, saved once the replica has applied
    /// that entry.
    unsaved: Option<(u64, Vec<u8>)>,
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

/// A batch can trim earlier entries and install a newer snapshot. Both
/// checkpoints must be recoverable before either journal frame reaches disk.
pub(crate) struct Checkpoint {
    store: Box<Store>,
    archive: Archive,
    compact: Option<u64>,
    /// What the batch's compactions trim, in order.
    trimmed: Vec<Arc<Vec<Entry>>>,
    install: Option<u64>,
    stage: Option<Box<Stage>>,
}

impl Checkpoint {
    pub(crate) fn prepare(&mut self) -> Result<()> {
        if let Some(index) = self.compact {
            self.store.sync(index)?;
        }
        for entries in self.trimmed.drain(..) {
            self.archive.append(&entries)?;
        }
        if let Some(stage) = self.stage.take() {
            stage.prepare(self.install.expect("staged snapshot"))?;
        }
        Ok(())
    }

    /// Only a durable BASE can select a new live store.
    pub(crate) fn activate(&mut self) -> Result<()> {
        if let Some(index) = self.install {
            self.store.activate(index)?;
        }
        Ok(())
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
    pub(crate) fn with_log(
        saved: Saved,
        store: &Path,
        partition: Partition,
        node: u64,
        members: &[u64],
        journal: &Journal,
    ) -> Result<Self> {
        let (minimum, maximum) = journal.store_range(partition.prefix);
        store::recover(store, journal.id(), partition.prefix, minimum)?;
        let store = Store::open(store, journal.id(), partition.prefix, minimum, maximum)?;
        Ok(Self {
            partition,
            replica: Replica::new(saved, node, members, partition.prefix)?,
            compaction_floor: 1 << 20,
            store: Some(Box::new(store)),
            archive: journal.archive(partition.prefix),
            deferred: Vec::new(),
            streaming: false,
            pending_install: None,
            bindings: BTreeMap::new(),
            last_job: AgentId(0),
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
            ready: BTreeSet::new(),
            backlog: HashMap::new(),
            waiting: VecDeque::new(),
            released: Vec::new(),
            mail: Vec::new(),
            receipts: Vec::new(),
            unsaved: None,
            unstored: HashMap::new(),
            unwritten: Vec::new(),
            stopped: false,
            journal: None,
        })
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
                runtime.ready.insert(id);
            }
            runtime.flush()
        })
    }

    /// Campaigns to lead at once, as the controller designates a leader (L3-D1); groups also elect
    /// leaders on their own as their clocks run. The node serves once it wins and commits an entry
    /// of its own term.
    pub fn campaign(&mut self) -> Result<()> {
        self.change(|node| {
            node.replica.campaign()?;
            node.catch_up()
        })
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
            node.replica.receive(message)?;
            node.catch_up()
        })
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

    pub(crate) fn submitted(&self) -> bool {
        self.replica.submitted()
    }

    pub(crate) fn queued_for_disk(&self) -> bool {
        self.replica.queued_for_disk()
    }

    /// A shared journal must complete this batch before taking another one.
    ///
    /// Only groups with a store barrier need to suspend application. Ordinary
    /// appends keep the store on the event loop, including during journal sync.
    pub(crate) fn take_writes(&mut self) -> (Vec<Write>, Option<Checkpoint>) {
        let mut writes = self.replica.take_writes();
        let mut compact = None;
        let mut trimmed = Vec::new();
        let mut staged = None;
        for write in &mut writes {
            match write {
                Write::Compact(snapshot, entries) => {
                    compact = Some(snapshot.get_metadata().index);
                    trimmed.push(entries.clone());
                }
                Write::Restore(snapshot) => {
                    // Without a staged store, the snapshot carries the agents' state itself.
                    if let Some((index, stage)) = self.pending_install.take() {
                        assert_eq!(snapshot.get_metadata().index, index);
                        *write = Write::Install(mem::take(snapshot));
                        staged = Some((index, stage));
                    }
                }
                Write::Entries(_) | Write::State(_) | Write::Install(_) => {}
            }
        }
        assert!(
            self.pending_install.is_none(),
            "Raft queued a snapshot before preparing its store"
        );
        if compact.is_none() && staged.is_none() {
            return (writes, None);
        }
        let (install, stage) = staged.unzip();
        let checkpoint = Checkpoint {
            store: self.store.take().expect("one outstanding batch"),
            archive: mem::take(&mut self.archive),
            compact,
            trimmed,
            install,
            stage,
        };
        (writes, Some(checkpoint))
    }

    pub(crate) fn return_store(&mut self, checkpoint: Checkpoint) {
        assert!(self.store.is_none());
        self.store = Some(checkpoint.store);
        self.archive = checkpoint.archive;
    }

    /// What [`Runtime::take_writes`] returned is durable. Returns the calls that have committed
    /// since.
    pub(crate) fn persisted(&mut self) -> Result<Vec<Call>> {
        self.change(|runtime| {
            runtime.replica.persisted();
            runtime.catch_up()?;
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
            let (writes, mut checkpoint) = self.take_writes();
            if writes.is_empty() {
                return Ok(());
            }
            if let Some(barrier) = &mut checkpoint {
                barrier.prepare()?;
            }
            journal.write(self.partition.prefix, writes)?;
            journal.sync()?;
            if let Some(mut barrier) = checkpoint {
                barrier.activate()?;
                self.return_store(barrier);
            }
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
