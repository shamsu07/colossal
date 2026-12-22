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

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;
use std::{fmt, io, mem};

use raft::eraftpb::Message;
use sha2::{Digest, Sha256};

use crate::agent::{
    Agent, AgentId, Answer, Call, Event, Handle, Job, State, Status, Step, Template, TenantId,
};
use crate::journal::{Journal, Saved, Write};
use crate::partition::{Admission, Channels, Letter, Mail, Partition, envelope};
use crate::record::{self, AgentRecord, Batch, Record, RequestId};
use crate::replica::Replica;
use crate::store::{self, Stage, Store};
use crate::worker::Workers;
use crate::{Error, Result};

mod replay;

pub use replay::{Divergence, Replay, replay};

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
    /// A checkpoint temporarily lends the store to the journal writer.
    store: Option<Box<Store>>,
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
    compact: Option<u64>,
    install: Option<u64>,
    stage: Option<Box<Stage>>,
}

impl Checkpoint {
    pub(crate) fn prepare(&mut self) -> Result<()> {
        if let Some(index) = self.compact {
            self.store.sync(index)?;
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
        if template.wasm().len() > 16 << 20 {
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
                runtime.usage.queued -= parked_bytes(&record);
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

    /// Bind a known agent before its first durable input. A parked input has no owner yet.
    fn bind(&mut self, id: AgentId) {
        if let Some(agent) = self.agents.get(&id)
            && let std::collections::btree_map::Entry::Vacant(entry) = self.bindings.entry(id)
        {
            let (tenant, revision) = agent.binding();
            entry.insert((tenant, revision));
            self.batch.append_binding(id, tenant, revision);
        }
    }

    /// Queues `event` for agent `id`, which may be added later. Fails with [`Error::Busy`] if the
    /// agent's tenant has 16 MiB of input waiting on this partition or its aggregate budget
    /// is full. Results have a separate allowance so they can clear a full input queue.
    pub fn send(&mut self, id: AgentId, event: &[u8]) -> Result<()> {
        self.check_serving()?;
        if !self.partition.holds(id) {
            return Err(Error::WrongPartition);
        }
        self.admit(id, event)?;
        self.queue(id, Event::Message(event.to_vec()));
        Ok(())
    }

    /// Queues `event` for agent `id` unless an input with the same `request` was taken recently,
    /// so a client can send it again until it hears that it committed. The partition remembers its
    /// last 100,000 keyed inputs and grants. Reusing `request` for another event fails with
    /// [`Error::RequestReused`], and new input fails as [`Runtime::send`] does.
    pub fn send_once(&mut self, request: RequestId, id: AgentId, event: &[u8]) -> Result<()> {
        self.check_serving()?;
        if !self.partition.holds(id) {
            return Err(Error::WrongPartition);
        }
        match self.requests.get(request) {
            Some(taken) if taken.digest != digest_of(id, event) => {
                Err(Error::RequestReused(request))
            }
            Some(_) => Ok(()),
            None => {
                self.admit(id, event)?;
                self.bind(id);
                self.batch.append_input(request, id, event);
                if self.agents.contains_key(&id) {
                    self.ready.insert(id);
                }
                self.apply(Record::Input {
                    request,
                    agent: id,
                    event: event.to_vec(),
                });
                Ok(())
            }
        }
    }

    /// Takes mail from another partition. A message becomes an event for its agent, unless it was
    /// taken before or came ahead of one still missing, and is acknowledged once that commits. A
    /// message for an agent whose tenant has too much waiting is refused instead, and goes back to
    /// its sender as a bounce. Bounces are never refused.
    ///
    /// An acknowledgement says how much room the agent's tenant has left, and the sender holds
    /// further messages for that tenant's agents until there is room for them, so that they
    /// wait instead of bouncing. A sender that holds messages asks for the room every
    /// [`Runtime::resend`].
    pub fn deliver(&mut self, mail: Mail) -> Result<()> {
        self.check_serving()?;
        if mail.to() != self.partition {
            return Err(Error::WrongPartition);
        }
        self.reserve_entry()?;
        match mail {
            Mail::Message {
                from,
                seq,
                agent,
                letter,
                ..
            } => {
                if !self.partition.holds(agent) {
                    return Err(Error::WrongPartition);
                }
                match self.channels.admit(from, seq) {
                    Admission::Take => {
                        let size = envelope(letter.message());
                        if size > MAX_BACKLOG || self.queued() + size > MAX_QUEUE {
                            // No acknowledgement until the event or its bounce fits.
                            return Err(Error::Busy);
                        }
                        self.take(from, seq, agent, letter);
                        let ack = self.ack(from, seq, agent);
                        self.unproposed.push(Release::Mail(ack));
                    }
                    Admission::Taken {
                        acked: Some(through),
                    } => {
                        let ack = self.ack(from, through, agent);
                        self.mail.push(ack);
                    }
                    Admission::Taken { acked: None } | Admission::Early => {}
                }
            }
            Mail::Ack {
                from,
                through,
                rooms,
                ..
            } => {
                if rooms.len() <= MAX_GRANTS && self.channels.is_new_ack(from, through, &rooms) {
                    self.batch.append_acked(from, through, &rooms);
                    let sent = self.channels.acknowledge(from, through, &rooms);
                    self.unproposed.extend(sent.into_iter().map(Release::Mail));
                }
            }
            Mail::Blocked { from, tenants, .. } => {
                if tenants.len() > MAX_GRANTS {
                    return Err(Error::Busy);
                }
                let rooms = tenants
                    .into_iter()
                    .map(|tenant| (tenant, self.room(tenant)));
                self.mail.push(Mail::Ack {
                    from: self.partition,
                    to: from,
                    through: self.channels.acknowledged(from),
                    rooms: rooms.collect(),
                });
            }
        }
        Ok(())
    }

    /// An acknowledgement to `from` through `through`, with the room left for `agent`'s tenant.
    fn ack(&self, from: Partition, through: u64, agent: AgentId) -> Mail {
        let tenant = self.agents.get(&agent).map(Agent::tenant);
        Mail::Ack {
            from: self.partition,
            to: from,
            through,
            rooms: tenant
                .map(|tenant| (tenant, self.room(tenant)))
                .into_iter()
                .collect(),
        }
    }

    /// Mail for the caller to carry to other partitions. Each message leaves once it commits here,
    /// and again whenever a new leader of this partition starts to serve, until it is acknowledged.
    pub fn take_mail(&mut self) -> Vec<Mail> {
        if self.stopped {
            return Vec::new();
        }
        mem::take(&mut self.mail)
    }

    /// Asks for `token` back from [`Runtime::take_receipts`] once the input this node has taken so
    /// far has committed, so the caller can tell its clients.
    pub fn receipt(&mut self, token: u64) {
        if !self.is_serving() {
            self.receipts.push(Receipt::Unknown(token));
        } else if !self.batch.is_empty() {
            self.unproposed.push(Release::Receipt(token));
        } else if let Some((_, releases)) = self.sealed.last_mut() {
            releases.push(Release::Receipt(token));
        } else {
            self.waiting
                .push_back((self.applied, Release::Receipt(token)));
        }
    }

    pub fn take_receipts(&mut self) -> Vec<Receipt> {
        mem::take(&mut self.receipts)
    }

    /// On the serving leader, sends every unacknowledged message again, for any lost on the way,
    /// and asks for room wherever messages are held.
    pub fn resend(&mut self) {
        if self.is_serving() {
            self.mail.extend(self.channels.unacked());
            self.mail.extend(self.channels.blocked());
        }
    }

    /// Lets agent `holder` message agent `target`, an agent of `tenant`, through the returned
    /// handle. Either agent may be added later. Tell the holder its handle, for example in an
    /// event.
    pub fn grant(&mut self, holder: AgentId, target: AgentId, tenant: TenantId) -> Result<Handle> {
        self.check_serving()?;
        if !self.partition.holds(holder) {
            return Err(Error::WrongPartition);
        }
        if self.usage.grants >= MAX_GRANTS
            || (!self.agents.contains_key(&holder) && self.queued() + 128 > MAX_QUEUE)
        {
            return Err(Error::Busy);
        }
        self.reserve_entry()?;
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let handle = Handle(u64::from_le_bytes(bytes));
        self.bind(holder);
        self.batch.append_grant(holder, handle, target, tenant);
        let grant = AgentRecord::Grant {
            handle,
            target,
            tenant,
        };
        self.apply(Record::Agent(holder, grant));
        Ok(handle)
    }

    /// Like [`Runtime::grant`], but remembers the handle within the input retry window.
    pub fn grant_once(
        &mut self,
        request: RequestId,
        holder: AgentId,
        target: AgentId,
        tenant: TenantId,
    ) -> Result<Handle> {
        self.check_serving()?;
        if !self.partition.holds(holder) {
            return Err(Error::WrongPartition);
        }
        if !self.agents.contains_key(&holder) {
            return Err(Error::NoAgent(holder));
        }
        let digest = Sha256::new()
            .chain_update(b"grant")
            .chain_update(holder.0.to_le_bytes())
            .chain_update(target.0.to_le_bytes())
            .chain_update(tenant.0.to_le_bytes())
            .finalize()
            .into();
        if let Some(taken) = self.requests.get(request) {
            return taken
                .handle
                .filter(|_| taken.digest == digest)
                .ok_or(Error::RequestReused(request));
        }
        let handle = self.grant(holder, target, tenant)?;
        self.batch.append_request(request, digest, Some(handle));
        self.requests.take(request, digest, Some(handle));
        Ok(handle)
    }

    /// Reserve one attempt for a trusted host whose provider cannot deduplicate.
    /// Use a fresh receipt token. Propose the claim and submit the call only after
    /// [`Receipt::Committed`] for that token. Never submit on [`Receipt::Unknown`].
    /// A committed claim survives failover as an uncertain call until a verified
    /// result arrives, even if the host crashed before sending anything.
    pub fn claim_call(&mut self, call: &Call, token: u64) -> Result<()> {
        self.check_serving()?;
        if self.agents.get(&call.agent).is_some_and(Agent::uncertain) {
            return Err(Error::NotWaiting {
                agent: call.agent,
                call: call.id,
            });
        }
        self.mark_uncertain(call)?;
        self.receipt(token);
        Ok(())
    }

    /// Pauses reissue of a call whose outcome is unknown. Propose the change before relying
    /// on it. A crash before commitment still requires downstream idempotency.
    pub fn mark_uncertain(&mut self, call: &Call) -> Result<()> {
        self.check_serving()?;
        self.split_entry();
        let agent = self
            .agents
            .get_mut(&call.agent)
            .ok_or(Error::NoAgent(call.agent))?;
        if agent.pending_call().as_ref() != Some(call) {
            return Err(Error::NotWaiting {
                agent: call.agent,
                call: call.id,
            });
        }
        if !agent.uncertain() {
            self.batch.append_uncertain(call.agent);
            agent.mark_uncertain();
        }
        Ok(())
    }

    /// On the leader, inspect the call awaiting reconciliation. After checking the provider
    /// by call ID, pass its confirmed result to [`Runtime::resume`] and propose it.
    pub fn uncertain_call(&self, id: AgentId) -> Result<Option<Call>> {
        self.check_serving()?;
        let agent = self.agents.get(&id).ok_or(Error::NoAgent(id))?;
        Ok(if agent.uncertain() {
            agent.pending_call()
        } else {
            None
        })
    }

    pub(crate) fn releasable(&self, id: AgentId) -> Option<Call> {
        self.check_serving().ok()?;
        self.agents.get(&id)?.releasable()
    }

    /// Stages the result of `call` for the next proposal, independently of its continuation.
    /// A late duplicate fails with [`Error::NotWaiting`]. On [`Error::Busy`], retry the
    /// same result after proposing and running ready continuations.
    pub fn resume(&mut self, call: &Call, result: &[u8]) -> Result<()> {
        self.check_serving()?;
        self.split_entry();
        let agent = self
            .agents
            .get_mut(&call.agent)
            .ok_or(Error::NoAgent(call.agent))?;
        if agent.tenant() != call.tenant || result.len() > 8 << 20 {
            return Err(Error::Refused(
                "invalid call tenant or oversized result".into(),
            ));
        }
        agent.deliver(
            call.id,
            result,
            MAX_RESULTS.saturating_sub(self.usage.results),
        )?;
        self.usage.results += result.len();
        self.batch.append_response(call.agent, result);
        self.ready.insert(call.agent);
        Ok(())
    }

    /// Starts a bounded wave of ready steps for the caller to run and bring back to
    /// [`Runtime::finish`]. Only the serving leader runs agents.
    pub fn take_jobs(&mut self) -> Result<Vec<Job>> {
        self.take_up_to(usize::MAX)
    }

    /// Load only jobs that workers have capacity to accept, rotating past busy low IDs.
    pub(crate) fn take_up_to(&mut self, limit: usize) -> Result<Vec<Job>> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        // A failed state read can strand jobs already removed from the ready set.
        let jobs = self.start_jobs(limit);
        self.stopped = jobs.is_err();
        jobs
    }

    fn start_jobs(&mut self, limit: usize) -> Result<Vec<Job>> {
        use std::ops::Bound::{Excluded, Unbounded};
        let mut jobs = Vec::new();
        // No commits can race this wave. Open the table only if a job starts.
        let mut view = None;
        while self.serving
            && let Some(store) = self.store.as_deref()
            && jobs.len() < limit
            && self.usage.jobs < MAX_JOBS
            && self.usage.job_bytes <= MAX_JOB_BYTES - (64 << 20)
            && self.usage.pending + self.batch.len() < MAX_PENDING
        {
            let mut later = self.ready.range((Excluded(self.last_job), Unbounded));
            let Some(&id) = later.next().or_else(|| self.ready.first()) else {
                break;
            };
            self.last_job = id;
            self.ready.remove(&id);
            if let Some(agent) = self.agents.get_mut(&id) {
                let unstored = &self.unstored;
                if let Some(job) = agent.start(|| {
                    let state = match &view {
                        Some(state) => state,
                        None => view.insert(store.view()?),
                    };
                    read_state(state, unstored, id)
                })? {
                    self.usage.job_bytes += agent.job_bytes();
                    self.usage.jobs += 1;
                    jobs.push(job);
                }
            }
        }
        for job in &jobs {
            self.bind(job.agent);
        }
        Ok(jobs)
    }

    /// Journals the step `answer` is for, to be proposed with the next entry. An answer to a job
    /// this node no longer waits on, such as one it handed out before it lost the lead, is dropped.
    pub fn finish(&mut self, answer: Answer) {
        if self.is_serving() {
            self.journal_step(answer);
        }
    }

    /// Proposes what this node has taken and journaled since it last did, in bounded entries, and
    /// returns the calls that have committed since.
    pub fn propose(&mut self) -> Result<Vec<Call>> {
        self.change(Self::propose_batch)?;
        Ok(mem::take(&mut self.released))
    }

    /// Runs steps in `workers`, one at a time, until no agent has one to start or the pending
    /// byte budget fills, then proposes them. A node runs steps beside its loop instead.
    ///
    /// A worker that doesn't start leaves its step out for good, so the runtime stops.
    pub fn run(&mut self, workers: &mut Workers) -> Result<Vec<Call>> {
        self.change(|runtime| {
            loop {
                let jobs = runtime.start_jobs(1)?;
                if jobs.is_empty() {
                    return runtime.propose_batch();
                }
                for job in jobs {
                    runtime.journal_step(workers.run(job)?);
                }
            }
        })?;
        Ok(mem::take(&mut self.released))
    }

    /// This replica's committed state. For a quorum-confirmed read use the network client.
    pub fn state(&self, id: AgentId) -> Result<State> {
        self.committed_state(id)
    }

    pub(crate) fn committed_state(&self, id: AgentId) -> Result<State> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        if !self.agents.contains_key(&id) {
            return Err(Error::NoAgent(id));
        }
        Ok(self.store().ok_or(Error::Busy)?.state(id)?)
    }

    pub(crate) fn submitted(&self) -> bool {
        self.replica.submitted()
    }

    pub(crate) fn queued_for_disk(&self) -> bool {
        self.replica.queued_for_disk()
    }

    /// A shared journal must complete this batch before taking another one.
    pub(crate) fn take_writes(&mut self) -> (Vec<Write>, Option<Checkpoint>) {
        let mut writes = self.replica.take_writes();
        if let Some((index, _)) = &self.pending_install {
            let restore = writes
                .iter_mut()
                .find(|write| matches!(write, Write::Restore(_)))
                .expect("Raft queued a snapshot before preparing its store");
            if let Write::Restore(snapshot) = restore {
                assert_eq!(snapshot.get_metadata().index, *index);
                *restore = Write::Install(mem::take(snapshot));
            }
        }
        let checkpoint = self.take_checkpoint(&writes);
        (writes, checkpoint)
    }

    /// Only groups with a store barrier need to suspend application. Ordinary
    /// appends keep the store on the event loop, including during journal sync.
    fn take_checkpoint(&mut self, writes: &[Write]) -> Option<Checkpoint> {
        let compact = writes.iter().rev().find_map(|write| match write {
            Write::Compact(snapshot, _) => Some(snapshot.get_metadata().index),
            _ => None,
        });
        if compact.is_none() && self.pending_install.is_none() {
            return None;
        }
        let (install, stage) = self.pending_install.take().unzip();
        assert!(install.is_none() || self.replica.installing());
        Some(Checkpoint {
            store: self.store.take().expect("one outstanding batch"),
            compact,
            install,
            stage,
        })
    }

    pub(crate) fn return_store(&mut self, checkpoint: Checkpoint) {
        assert!(self.store.is_none());
        self.store = Some(checkpoint.store);
    }

    /// Leaves the store and the log complete for a reader of their files.
    pub(crate) fn final_commit(&mut self) -> Result<Option<Write>> {
        let store = self.store.as_mut().ok_or(Error::Busy)?;
        store.sync(self.replica.applied())?;
        self.replica.final_commit()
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

    fn check_serving(&self) -> Result<()> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        if !self.serving {
            return Err(Error::NotServing);
        }
        Ok(())
    }

    /// Takes the `seq`th message from `from`, for `agent`: as an event, or as a bounce for its
    /// sender if `agent`'s tenant has too much waiting.
    fn take(&mut self, from: Partition, seq: u64, agent: AgentId, letter: Letter) {
        let event = match letter {
            Letter::Sent {
                sender,
                handle,
                message,
            } if !self.has_room(agent, &message) => {
                self.batch
                    .append_refused(from, seq, sender, handle, &message);
                self.channels.take(from, seq);
                let mail = self.channels.bounce(sender, handle, message);
                self.unproposed.push(Release::Mail(mail));
                return;
            }
            Letter::Sent { message, .. } => Event::Message(message),
            Letter::Bounced { handle, message } => Event::Bounced { handle, message },
        };
        self.bind(agent);
        self.batch.append_received(from, seq, agent, &event);
        if self.agents.contains_key(&agent) {
            self.ready.insert(agent);
        }
        self.apply(Record::Received {
            from,
            seq,
            agent,
            event,
        });
    }

    /// Logical bytes charged to this replica's inboxes, parked records and mail.
    pub(crate) fn queued(&self) -> usize {
        self.usage.queued + self.channels.bytes()
    }

    fn reserve_entry(&mut self) -> Result<()> {
        if self.usage.pending + self.batch.len() >= MAX_PENDING {
            return Err(Error::Busy);
        }
        self.split_entry();
        Ok(())
    }

    /// Never split a single operation or a step from the mail it emits. If only a
    /// prefix commits, the next leader can recover each committed operation in full.
    fn split_entry(&mut self) {
        if self.batch.len() >= SPLIT_AT {
            self.seal();
        }
    }

    fn seal(&mut self) {
        self.usage.pending += self.batch.len();
        self.sealed.push((
            mem::take(&mut self.batch).into_bytes(),
            mem::take(&mut self.unproposed),
        ));
    }

    fn admit(&mut self, id: AgentId, event: &[u8]) -> Result<()> {
        if !self.has_room(id, event) || self.queued() + envelope(event) > MAX_QUEUE - MAX_BACKLOG {
            return Err(Error::Busy);
        }
        self.reserve_entry()
    }

    /// Whether agent `id`'s tenant can have more waiting. An agent not added yet has no tenant to
    /// count against.
    fn has_room(&self, id: AgentId, message: &[u8]) -> bool {
        let room = self
            .agents
            .get(&id)
            .map_or(MAX_BACKLOG as u64, |agent| self.room(agent.tenant()));
        crate::agent::footprint(message) as u64 <= room
    }

    /// What more `tenant` can have waiting here: in its agents' queues, and sent by them and held
    /// for credit.
    fn room(&self, tenant: TenantId) -> u64 {
        let queued = self.backlog.get(&tenant).copied().unwrap_or(0);
        let waiting = queued + self.channels.held(tenant);
        MAX_BACKLOG.saturating_sub(waiting) as u64
    }

    /// The tenant of agent `id`, if it has been added.
    pub(crate) fn tenant(&self, id: AgentId) -> Option<TenantId> {
        self.agents.get(&id).map(Agent::tenant)
    }

    fn journal_step(&mut self, answer: Answer) {
        let id = answer.agent;
        let queued = self.queued();
        self.split_entry();
        let Some(agent) = self.agents.get_mut(&id) else {
            return;
        };
        let bytes = agent.job_bytes();
        let Some(step) = agent.finish(answer) else {
            return;
        };
        self.usage.job_bytes -= bytes;
        self.usage.jobs -= 1;
        self.usage.results -= step.result.as_ref().map_or(0, Vec::len);
        let messages: usize = step.messages().map(|(_, message)| envelope(message)).sum();
        let waits = step.status == Status::Waiting;
        let freed = if waits {
            0
        } else {
            agent.inbox().next().map_or(0, Event::envelope)
        };
        let rejected = (waits
            && (!agent.fits_history(&step)
                || self.usage.histories + step.footprint() > MAX_HISTORIES))
            || (messages > 0 && queued - freed + messages > MAX_QUEUE - MAX_BACKLOG);
        let step = if rejected {
            // The worker outcome still belongs to replay. Never publish an effect or
            // commit writes from a step the partition lacked room to keep.
            self.batch.append_rejected(id, &step);
            step.abort()
        } else {
            self.batch.append_step(id, &step);
            step
        };
        self.usage.step(agent, &step);
        let sender = (id, agent.tenant());
        let sent: Vec<_> = step
            .messages()
            .map(|(handle, message)| {
                let target = agent.target(handle).expect("checked before it was taken");
                (handle, target, message.to_vec())
            })
            .collect();
        let backlog = self.backlog.entry(agent.tenant()).or_default();
        let writes = settle(agent, step, backlog);
        self.unproposed
            .extend(agent.releasable().map(Release::Call));
        self.ready.insert(id);
        if !writes.is_empty() {
            let (entries, held) = self.unstored.entry(id).or_default();
            *entries += 1;
            held.extend(writes.clone());
            self.unproposed.push(Release::Store(id, writes));
        }
        for (handle, to, message) in sent {
            self.route(sender, handle, to, message);
        }
    }

    /// Sends `message`, which `sender` sent through its `handle`, to `to`, both an agent and its
    /// tenant. In this partition it is queued if `to`'s tenant has room, and bounces back if not.
    /// In another, whose leader decides, it is mailed, or held until that leader says there is
    /// room for it, unless `sender`'s tenant has no room to hold it either, when it bounces.
    fn route(
        &mut self,
        (sender, tenant): (AgentId, TenantId),
        handle: Handle,
        (to, to_tenant): (AgentId, TenantId),
        message: Vec<u8>,
    ) {
        let here = self.partition.holds(to);
        if here && self.has_room(to, &message) {
            self.queue(to, Event::Message(message));
        } else if here
            || (self.channels.must_wait(to, to_tenant) && !self.has_room(sender, &message))
        {
            self.queue(sender, Event::Bounced { handle, message });
        } else {
            self.batch
                .append_sent((sender, tenant), handle, (to, to_tenant), &message);
            let letter = Letter::Sent {
                sender,
                handle,
                message,
            };
            if let Some(mail) = self.channels.send(tenant, to, to_tenant, letter) {
                self.unproposed.push(Release::Mail(mail));
            }
        }
    }

    fn propose_batch(&mut self) -> Result<()> {
        // change() holds the fail-stop guard throughout this internal operation.
        if !self.serving {
            return Err(Error::NotServing);
        }
        if !self.batch.is_empty() {
            self.seal();
        }
        for (entry, releases) in self.sealed.drain(..) {
            let bytes = entry.len();
            let index = self.replica.propose(entry)?;
            debug_assert!(index > self.applied);
            self.applied = index;
            self.waiting.push_back((index, Release::Bytes(bytes)));
            self.waiting
                .extend(releases.into_iter().map(|release| (index, release)));
        }
        self.catch_up()
    }

    /// Applies newly committed entries, releases calls that have committed, writes what they
    /// wrote to the store, and snapshots the state when the log has grown.
    ///
    /// A deposed leader first discards what it ran ahead of the log, and starts again from its
    /// snapshot. So does a replica whose leader sent a snapshot in place of entries it lacked. A
    /// new leader releases pending calls without responses or reconciliation markers.
    fn catch_up(&mut self) -> Result<()> {
        let mut committed = self.replica.advance();
        // A peer snapshot replaces the log. Never advance the store past a snapshot that
        // could still disappear on a crash. persisted() calls us again after the sync.
        if self.replica.restoring() {
            if self.serving {
                self.reset();
            }
            return Ok(());
        }
        let deposed = self.serving && !self.replica.can_serve();
        if deposed || self.replica.snapshot().0 > self.applied {
            self.reset();
            self.restore()?;
            committed = self.replica.committed_entries()?;
        }
        for entry in committed {
            if entry.index <= self.applied {
                continue;
            }
            for record in record::decode(&entry.data)? {
                self.apply_committed(record)?;
            }
            self.applied = entry.index;
        }
        if !self.serving && self.replica.can_serve() {
            self.serving = true;
            self.released
                .extend(self.agents.values().filter_map(Agent::releasable));
            self.mail.extend(self.channels.lead());
            self.ready.extend(self.agents.keys());
        }
        let commit = self.replica.applied();
        // A full commit needs one index check. Otherwise stop at the first pending entry.
        let waiting = &mut self.waiting;
        let ready = if waiting.back().is_some_and(|(index, _)| *index <= commit) {
            waiting.len()
        } else {
            waiting
                .iter()
                .take_while(|(index, _)| *index <= commit)
                .count()
        };
        for (_, release) in waiting.drain(..ready) {
            match release {
                Release::Bytes(bytes) => self.usage.pending -= bytes,
                Release::Call(call) => self.released.push(call),
                Release::Receipt(token) => self.receipts.push(Receipt::Committed(token)),
                Release::Mail(mail) => {
                    match mail {
                        Mail::Ack { to, through, .. } => self.channels.acked(to, through),
                        Mail::Message { to, seq, .. } => self.channels.release(to, seq),
                        Mail::Blocked { .. } => {}
                    }
                    self.mail.push(mail);
                }
                Release::Store(id, writes) => {
                    let (entries, _) = self.unstored.get_mut(&id).expect("held until stored");
                    *entries -= 1;
                    if *entries == 0 {
                        self.unstored.remove(&id);
                    }
                    self.unwritten.push((id, writes));
                }
            }
        }
        self.flush()?;
        // A follower that installs a snapshot lacks what the entries it covers wrote. The store
        // may also hold what later entries wrote, which the follower then writes again.
        let store = self.store.as_deref_mut().ok_or(Error::Stopped)?;
        self.replica.fill_snapshots(|data| {
            let metadata = record::metadata_len(data)?;
            if metadata > record::MAX_SNAPSHOT {
                return Err(Error::Busy);
            }
            if self.streaming {
                data.truncate(metadata);
            } else if metadata == data.len()
                && !store.each(|id, state| record::append_snapshot_state(data, id, &state))?
            {
                return Err(Error::Busy);
            }
            Ok(())
        })?;
        self.compact()
    }

    fn flush(&mut self) -> Result<()> {
        self.store
            .as_mut()
            .ok_or(Error::Stopped)?
            .write(self.replica.applied(), mem::take(&mut self.unwritten))?;
        Ok(())
    }

    /// Rebuilds the state from the snapshot the log starts from.
    fn restore(&mut self) -> Result<()> {
        let (index, snapshot) = self.replica.snapshot();
        for record in record::decode(snapshot)? {
            self.apply_committed(record)?;
        }
        self.applied = index;
        Ok(())
    }

    /// Snapshots the state once the log has outgrown its last snapshot, and saves the snapshot,
    /// trimming the log behind it, once the replica has applied the entries it holds (see
    /// [`Replica::applied`]). The state is that of
    /// the entries through `applied` only while the leader has nothing unproposed, so a leader
    /// can snapshot what it has run ahead of the log and need not stop to let commits catch up.
    fn compact(&mut self) -> Result<()> {
        let ahead = self.applied > self.replica.snapshot().0;
        if ahead
            && self.unsaved.is_none()
            && self.batch.is_empty()
            && self.sealed.is_empty()
            && self.replica.wants_snapshot(self.compaction_floor)
        {
            self.unsaved = Some((self.applied, self.snapshot()));
        }
        let applied = self.replica.applied();
        if let Some((index, snapshot)) = self.unsaved.take_if(|(index, _)| *index <= applied) {
            // The writer syncs the store before this COMPACT frame can reach disk.
            self.replica.compact(index, snapshot)?;
        }
        Ok(())
    }

    /// The state as records that rebuild it, without the agents' state, which the store holds,
    /// and without what only a leader knows. An open invocation keeps its steps, so it replays as
    /// before (L2-D5). Agents go in order of id, so that a snapshot of the same state is the same
    /// bytes on every replica.
    fn snapshot(&self) -> Vec<u8> {
        // State changes little between snapshots, so the last one tells how much room to reserve.
        let last = self.replica.snapshot().1.len();
        let mut batch = Batch::with_capacity(last + last / 8);
        for (&id, &(tenant, revision)) in &self.bindings {
            batch.append_binding(id, tenant, revision);
        }
        let agents: BTreeMap<_, _> = self.agents.iter().collect();
        for (&id, agent) in agents {
            for (handle, target, tenant) in agent.capabilities() {
                batch.append_grant(id, handle, target, tenant);
            }
            for event in agent.inbox() {
                batch.append_event(id, event);
            }
            for step in agent.in_flight() {
                batch.append_step(id, step);
            }
            if let Some(result) = agent.response() {
                batch.append_response(id, result);
            } else if agent.uncertain() {
                batch.append_uncertain(id);
            }
        }
        let parked: BTreeMap<_, _> = self.parked.iter().collect();
        for (&id, records) in parked {
            for record in records {
                batch.append_agent(id, record);
            }
        }
        for request in &self.requests.recent {
            batch.append_request(request.id, request.digest, request.handle);
        }
        for channel in self.channels.snapshot() {
            batch.append_channel(&channel);
        }
        batch.into_bytes()
    }

    fn reset(&mut self) {
        for agent in self.agents.values_mut() {
            agent.reset();
        }
        self.parked.clear();
        self.bindings.clear();
        self.channels = Channels::new(self.partition);
        self.requests = Requests::default();
        self.applied = 0;
        self.serving = false;
        self.batch = Batch::default();
        self.usage = Usage::default();
        let held = self.unproposed.drain(..);
        let held = held.chain(self.sealed.drain(..).flat_map(|(_, releases)| releases));
        let held = held.chain(self.waiting.drain(..).map(|(_, release)| release));
        self.receipts
            .extend(held.filter_map(|release| match release {
                Release::Receipt(token) => Some(Receipt::Unknown(token)),
                Release::Call(_) | Release::Mail(_) | Release::Store(..) | Release::Bytes(_) => {
                    None
                }
            }));
        self.ready.clear();
        self.backlog.clear();
        self.released.clear();
        self.mail.clear();
        self.unsaved = None;
        self.unstored.clear();
    }

    /// Queues `event` for agent `id`, of this partition.
    fn queue(&mut self, id: AgentId, event: Event) {
        self.bind(id);
        self.batch.append_event(id, &event);
        if self.agents.contains_key(&id) {
            self.ready.insert(id);
        }
        self.apply_to(id, AgentRecord::Event(event));
    }

    fn apply_committed(&mut self, record: Record) -> Result<()> {
        if let Record::Binding(id, tenant, revision) = &record {
            let binding = (*tenant, *revision);
            if self
                .bindings
                .get(id)
                .is_some_and(|expected| *expected != binding)
                || self
                    .agents
                    .get(id)
                    .is_some_and(|agent| agent.binding() != binding)
            {
                return Err(Error::Revision(*id));
            }
        }
        self.apply(record);
        Ok(())
    }

    fn apply(&mut self, record: Record) {
        match record {
            Record::Binding(id, tenant, revision) => {
                self.bindings.insert(id, (tenant, revision));
            }
            Record::Agent(id, AgentRecord::State(state)) => self.unwritten.push((id, state)),
            Record::Agent(id, record) => self.apply_to(id, record),
            Record::Sent {
                sender,
                tenant,
                handle,
                to,
                to_tenant,
                message,
            } => {
                let letter = Letter::Sent {
                    sender,
                    handle,
                    message,
                };
                self.channels.send(tenant, to, to_tenant, letter);
            }
            Record::Received {
                from,
                seq,
                agent,
                event,
            } => {
                self.channels.take(from, seq);
                self.apply_to(agent, AgentRecord::Event(event));
            }
            Record::Refused {
                from,
                seq,
                sender,
                handle,
                message,
            } => {
                self.channels.take(from, seq);
                self.channels.bounce(sender, handle, message);
            }
            Record::Acked { to, through, rooms } => {
                self.channels.acknowledge(to, through, &rooms);
            }
            Record::Input {
                request,
                agent,
                event,
            } => {
                // The state machine takes each id once, as in the Raft dissertation (6.3). The
                // leader checks first only to keep duplicates out of the log and refuse reuse.
                if self.requests.take(request, digest_of(agent, &event), None) {
                    self.apply_to(agent, AgentRecord::Event(Event::Message(event)));
                }
            }
            Record::Request {
                request,
                digest,
                handle,
            } => {
                self.requests.take(request, digest, handle);
            }
            Record::Channel(record) => self.channels.restore(record),
        }
    }

    fn apply_to(&mut self, id: AgentId, record: AgentRecord) {
        let record = match record {
            AgentRecord::Rejected(step) => AgentRecord::Step(step.abort()),
            other => other,
        };
        if let Some(agent) = self.agents.get_mut(&id) {
            match &record {
                AgentRecord::Event(event) => self.usage.queued += event.envelope(),
                AgentRecord::Response(result) => self.usage.results += result.len(),
                AgentRecord::Step(step) => {
                    // A snapshot contains all earlier waits but only the latest
                    // outstanding response. Retire just what was delivered here.
                    self.usage.results -= agent.response().map_or(0, <[u8]>::len);
                    self.usage.step(agent, step);
                }
                AgentRecord::Grant { .. } => self.usage.grants += 1,
                AgentRecord::Uncertain | AgentRecord::Rejected(_) | AgentRecord::State(_) => {}
            }
            let backlog = self.backlog.entry(agent.tenant()).or_default();
            let writes = apply(agent, record, backlog);
            if !writes.is_empty() {
                self.unwritten.push((id, writes));
            }
        } else {
            self.usage.queued += parked_bytes(&record);
            if matches!(record, AgentRecord::Grant { .. }) {
                self.usage.grants += 1;
            }
            self.parked.entry(id).or_default().push(record);
        }
    }
}

impl Usage {
    fn step(&mut self, agent: &Agent, step: &Step) {
        if step.status == Status::Waiting {
            self.histories += step.footprint();
        } else {
            self.histories -= agent.history_bytes();
            if let Some(event) = agent.inbox().next() {
                self.queued -= event.envelope();
            }
        }
    }
}

fn parked_bytes(record: &AgentRecord) -> usize {
    match record {
        AgentRecord::Event(event) => event.envelope(),
        AgentRecord::Response(result) => 128 + result.len(),
        AgentRecord::Step(step) | AgentRecord::Rejected(step) => 128 + step.footprint(),
        AgentRecord::Grant { .. } | AgentRecord::Uncertain | AgentRecord::State(_) => 128,
    }
}

/// Number of keyed inputs and grants in each partition's shared retry window.
const WINDOW: usize = 100_000;

/// The partition's last `WINDOW` requests. Every replica forgets them in the same order.
#[derive(Default)]
struct Requests {
    /// Oldest first, so that a snapshot takes one pass.
    recent: VecDeque<Request>,
    /// Where each request is in `recent`, counting those already forgotten.
    places: HashMap<RequestId, usize>,
    forgotten: usize,
}

struct Request {
    id: RequestId,
    /// Of what the request carried, to catch an id reused for another.
    digest: [u8; 32],
    /// What a grant returned.
    handle: Option<Handle>,
}

impl Requests {
    fn get(&self, id: RequestId) -> Option<&Request> {
        let place = self.places.get(&id)?;
        self.recent.get(place - self.forgotten)
    }

    /// Whether `id` is new, in which case it is remembered.
    fn take(&mut self, id: RequestId, digest: [u8; 32], handle: Option<Handle>) -> bool {
        if self.places.contains_key(&id) {
            return false;
        }
        if self.recent.len() == WINDOW
            && let Some(oldest) = self.recent.pop_front()
        {
            self.places.remove(&oldest.id);
            self.forgotten += 1;
        }
        self.places.insert(id, self.forgotten + self.recent.len());
        self.recent.push_back(Request { id, digest, handle });
        true
    }
}

fn digest_of(agent: AgentId, event: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"input")
        .chain_update(agent.0.to_le_bytes())
        .chain_update(event)
        .finalize()
        .into()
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

/// The byte budget for a tenant's queued input and held mail on this partition.
const MAX_BACKLOG: usize = 16 << 20;

/// What agent `id`'s finished invocations wrote: the store's, with what the leader holds back from
/// it laid over.
fn read_state(
    store: &store::StateView<'_>,
    unstored: &HashMap<AgentId, (usize, State)>,
    id: AgentId,
) -> Result<State> {
    let mut state = store.state(id)?;
    if let Some((_, held)) = unstored.get(&id) {
        state.extend(held.clone());
    }
    Ok(state)
}

/// Applies `record` to `agent`, counting what it queues or ends in `backlog`, its tenant's.
/// Returns what it writes to the agent's state.
fn apply(agent: &mut Agent, record: AgentRecord, backlog: &mut usize) -> State {
    match record {
        AgentRecord::Event(event) => {
            *backlog += event.footprint();
            agent.queue(event);
        }
        AgentRecord::Step(step) => return settle(agent, step, backlog),
        AgentRecord::Rejected(step) => return settle(agent, step.abort(), backlog),
        AgentRecord::Response(result) => agent.restore_response(result),
        AgentRecord::Uncertain => agent.mark_uncertain(),
        AgentRecord::Grant {
            handle,
            target,
            tenant,
        } => agent.grant(handle, target, tenant),
        AgentRecord::State(state) => return state,
    }
    State::new()
}

/// Returns what the step wrote, which is nothing unless it finished an invocation.
fn settle(agent: &mut Agent, step: Step, backlog: &mut usize) -> State {
    let Some((event, writes)) = agent.settle(step) else {
        return State::new();
    };
    *backlog = backlog
        .checked_sub(event.footprint())
        .expect("an event was counted when it was queued");
    writes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Output;

    #[test]
    fn job_waves_overlay_only_their_own_agents_pending_writes() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime =
            Runtime::open(&dir.path().join("journal"), Partition::ALL, 1, &[1]).unwrap();
        runtime.campaign().unwrap();
        let ids = [AgentId(1), AgentId(2)];
        for id in ids {
            runtime.add(id, TenantId(1), &Template::new(b"")).unwrap();
            runtime.send(id, b"first").unwrap();
        }
        let put = |value| Output::Put {
            key: "k".into(),
            value,
        };
        for job in runtime.take_jobs().unwrap() {
            let value = job.agent.to_string();
            runtime.finish(job.answer(Status::Done, vec![put(value)]));
        }
        runtime.propose().unwrap();
        runtime.send(ids[0], b"second").unwrap();
        let job = runtime.take_jobs().unwrap().pop().unwrap();
        runtime.finish(job.answer(Status::Done, vec![put("pending".into())]));
        assert_eq!(runtime.committed_state(ids[0]).unwrap()["k"], "1");
        for id in ids {
            runtime.send(id, b"next").unwrap();
        }
        let jobs = runtime.take_jobs().unwrap();
        assert_eq!(jobs.len(), 2);
        for job in jobs {
            assert_eq!(
                job.state["k"],
                if job.agent == ids[0] { "pending" } else { "2" }
            );
        }
        runtime.propose().unwrap();
        assert_eq!(runtime.committed_state(ids[0]).unwrap()["k"], "pending");
    }

    #[test]
    fn full_results_leave_the_call_pending_until_the_same_result_fits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = Runtime::open(&path, Partition::ALL, 1, &[1]).unwrap();
        runtime.campaign().unwrap();
        let id = AgentId(1);
        runtime.add(id, TenantId(1), &Template::new(b"")).unwrap();
        runtime.send(id, b"first").unwrap();
        let job = runtime.take_jobs().unwrap().pop().unwrap();
        runtime.finish(job.answer(Status::Waiting, vec![Output::Call(vec![])]));
        let call = runtime.propose().unwrap().pop().unwrap();
        runtime.usage.results = MAX_RESULTS;
        let mut stale = call.clone();
        stale.id.0 ^= 1;
        assert!(matches!(
            runtime.resume(&stale, b"late"),
            Err(Error::NotWaiting { .. })
        ));
        assert!(matches!(runtime.resume(&call, b"ok"), Err(Error::Busy)));
        assert_eq!(runtime.releasable(id).as_ref(), Some(&call));
        assert!(runtime.batch.is_empty());
        runtime.usage.results = 0;
        runtime.resume(&call, b"ok").unwrap();
        assert_eq!(runtime.usage.results, 2);
        let job = runtime.take_jobs().unwrap().pop().unwrap();
        assert_eq!(job.result.as_deref(), Some(&b"ok"[..]));
        runtime.finish(job.answer(Status::Done, vec![]));
        assert_eq!(runtime.usage.results, 0);
        assert_eq!(runtime.usage.histories, 0);
        assert_eq!(runtime.usage.job_bytes, 0);
        assert_eq!(runtime.queued(), 0);
    }

    #[test]
    fn sealed_entries_commit_separately_and_return_their_receipts_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = Runtime::open(&path, Partition::ALL, 1, &[1]).unwrap();
        runtime.campaign().unwrap();
        let before = runtime.applied;
        runtime.send(AgentId(1), b"first").unwrap();
        runtime.receipt(1);
        runtime.seal();
        runtime.receipt(2);
        runtime.send(AgentId(1), b"second").unwrap();
        runtime.receipt(3);
        runtime.propose().unwrap();
        assert_eq!(runtime.applied, before + 2);
        assert_eq!(runtime.usage.pending, 0);
        assert_eq!(runtime.take_receipts(), [1, 2, 3].map(Receipt::Committed));
        runtime.send(AgentId(1), b"third").unwrap();
        runtime.receipt(4);
        runtime.seal();
        runtime.reset();
        assert_eq!(runtime.take_receipts(), [Receipt::Unknown(4)]);
    }

    #[test]
    fn a_partial_commit_releases_receipts_and_retries_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let open = |id: u64| {
            let path = dir.path().join(id.to_string());
            Runtime::open(&path, Partition::ALL, id, &[1, 2]).unwrap()
        };
        let (mut leader, mut follower) = (open(1), open(2));
        leader.campaign().unwrap();
        while !leader.is_serving() {
            let messages = leader.take_messages();
            assert!(!messages.is_empty());
            for message in messages {
                follower.receive(message).unwrap();
            }
            for reply in follower.take_messages() {
                leader.receive(reply).unwrap();
            }
        }

        leader.send_once(RequestId(1), AgentId(1), b"one").unwrap();
        leader.receipt(1);
        leader.propose().unwrap();
        leader.send_once(RequestId(1), AgentId(1), b"one").unwrap();
        leader.receipt(2);
        for message in leader.take_messages() {
            follower.receive(message).unwrap();
        }

        // A retry of the first request after another proposal waits for both.
        leader.send(AgentId(1), b"two").unwrap();
        leader.receipt(3);
        leader.propose().unwrap();
        leader.send_once(RequestId(1), AgentId(1), b"one").unwrap();
        leader.receipt(4);
        assert!(leader.take_receipts().is_empty());
        for reply in follower.take_messages() {
            leader.receive(reply).unwrap();
        }
        assert_eq!(leader.take_receipts(), [1, 2].map(Receipt::Committed));
        leader.reset();
        assert_eq!(leader.take_receipts(), [3, 4].map(Receipt::Unknown));
    }

    #[test]
    fn requests_forget_the_oldest_beyond_the_window() {
        let mut requests = Requests::default();
        for id in 0..=u128::try_from(WINDOW).unwrap() {
            assert!(requests.take(RequestId(id), [7; 32], None));
        }
        assert!(!requests.take(RequestId(1), [7; 32], None));
        assert!(requests.get(RequestId(0)).is_none());
        let last = RequestId(u128::try_from(WINDOW).unwrap());
        assert_eq!(requests.get(last).map(|request| request.id), Some(last));
        assert!(requests.take(RequestId(0), [7; 32], None));
    }
}
