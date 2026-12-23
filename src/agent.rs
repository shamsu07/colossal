//! An agent: its capabilities, its queue of events, and the invocation it has open. Its state is
//! kept apart, in the partition's store, and read when a step starts.
//!
//! An invocation is the steps that handle one event. The agent never runs its own code: it hands
//! each step out as a [`Job`] for a worker, which replays the invocation's earlier steps on a fresh
//! instance and then runs the new one. So a step must replay exactly: it records the time and
//! random seed it saw, and runs on a fixed fuel budget. An agent has at most one step out at a
//! time, and takes an [`Answer`] only for that step (L1-D7).
//!
//! Nothing a worker returns is trusted: a step that breaks the rules fails. One of them is that an
//! agent reaches another only through a capability it was granted (L4), which it names by handle.

mod history;

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fmt, io, mem};

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use sha2::{Digest, Sha256};

use self::history::History;
pub use self::history::Response;
pub(crate) use self::history::{Ran, Step};
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentId(pub u64);

/// Whoever wrote an agent's code. Each tenant's agents run in a worker process of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TenantId(pub u64);

/// An agent's Wasm code. Only workers compile it, so the node never handles it as code. Clones
/// share it.
#[derive(Clone)]
pub struct Template(Arc<Module>);

struct Module {
    wasm: Box<[u8]>,
    revision: [u8; 32],
}

/// Random, and the same each time the call is released, so a server can deduplicate on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallId(pub u128);

/// How an agent names a capability it holds. Handles are random and local to their holder, so
/// one says nothing about any other agent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Handle(pub u64);

pub type State = BTreeMap<String, String>;

// Together with a history, an event and a result, a state fits a 64 MiB worker request.
pub(crate) const MAX_STATE: usize = 16 << 20;
pub(crate) const MAX_OUTPUTS: usize = 4096;

/// Where an agent's state says when an invocation last failed, and how, so that neither the agent
/// nor its client has to guess why an event had no effect.
const FAILED: &str = "rt.failed";
/// What a state leaves free, so that this always fits.
const FAILED_ROOM: usize = 128;

/// An external call an agent waits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub agent: AgentId,
    /// The trust domain the call is made in.
    pub tenant: TenantId,
    pub id: CallId,
    pub request: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Output {
    /// Staged until the invocation ends.
    Put {
        key: String,
        value: String,
    },
    Call(Vec<u8>),
    /// A call that has been answered, by the digest of its request. Never in what a worker
    /// returns.
    Called([u8; 32]),
    Send {
        to: Handle,
        message: Vec<u8>,
    },
}

/// What an invocation handles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    /// From a client or another agent.
    Message(Vec<u8>),
    /// A message the agent sent through `handle`, which its target's partition refused (L4-D2).
    Bounced { handle: Handle, message: Vec<u8> },
}

impl Event {
    fn message(&self) -> &[u8] {
        let (Self::Message(message) | Self::Bounced { message, .. }) = self;
        message
    }

    /// What the event takes of memory while it waits.
    pub(crate) fn footprint(&self) -> usize {
        footprint(self.message())
    }

    pub(crate) fn envelope(&self) -> usize {
        envelope(self.message())
    }
}

/// A fixed charge for the envelope, so a compiler's enum layout cannot change a tenant's
/// available credit across replicas. Covers the handle and a three-word byte buffer.
const EVENT_OVERHEAD: usize = 32;
const ROUTING_BYTES: usize = 96;

/// The backlog charge for `message` while it waits as an event or as mail.
pub(crate) fn footprint(message: &[u8]) -> usize {
    EVENT_OVERHEAD + message.len()
}

/// The charge for `message` against a partition's budget, which includes routing metadata even
/// when the message is still local.
pub(crate) fn envelope(message: &[u8]) -> usize {
    footprint(message) + ROUTING_BYTES
}

/// A fixed charge for each key of a state, beside the key and its value.
pub(crate) const PAIR_OVERHEAD: usize = 64;

/// What a key and its value count toward [`MAX_STATE`].
pub(crate) fn pair_footprint(key: &str, value: &str) -> usize {
    PAIR_OVERHEAD + key.len() + value.len()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Waiting,
    /// Commits the invocation's writes.
    Done,
    /// A trap, or a broken rule. Discards the invocation's writes.
    Failed,
    /// The partition had no room for what the step did. Discards the writes too. Never what a
    /// worker returns.
    Refused,
}

/// An agent's next step, for a worker to run (see [`Workers`](crate::Workers)).
#[derive(Debug)]
pub struct Job {
    pub(crate) agent: AgentId,
    pub(crate) tenant: TenantId,
    pub(crate) template: Template,
    /// As of the start of the invocation.
    pub(crate) state: State,
    pub(crate) event: Event,
    /// The invocation's steps so far, which the worker runs again first.
    pub(crate) replay: Vec<Step>,
    /// The input of the new step: `None` for the event.
    pub(crate) response: Option<Response>,
    pub(crate) time: i64,
    /// Random, so it also tells this step from any other.
    pub(crate) seed: [u8; 32],
}

/// What a worker made of a [`Job`]. Nothing in it is trusted.
#[derive(Debug)]
pub struct Answer {
    pub(crate) agent: AgentId,
    pub(crate) seed: [u8; 32],
    pub(crate) status: Status,
    pub(crate) outputs: Vec<Output>,
}

impl Job {
    pub(crate) fn answer(&self, status: Status, outputs: Vec<Output>) -> Answer {
        // The parent owns the job. A worker cannot claim a smaller starting state or
        // omit an earlier write when the parent checks the size after the last step.
        let (status, outputs) = if status == Status::Done && !self.fits_state(&outputs) {
            (Status::Failed, Vec::new())
        } else {
            (status, outputs)
        };
        Answer {
            agent: self.agent,
            seed: self.seed,
            status,
            outputs,
        }
    }

    fn fits_state(&self, outputs: &[Output]) -> bool {
        let changes = self
            .replay
            .iter()
            .flat_map(|step| &step.outputs)
            .chain(outputs)
            .filter_map(|output| match output {
                Output::Put { key, value } => Some((key, value)),
                Output::Call(_) | Output::Called(_) | Output::Send { .. } => None,
            });
        // Only build an overlay near the limit, where replacements can make room.
        let upper: usize = self
            .state
            .iter()
            .chain(changes.clone())
            .map(|(key, value)| pair_footprint(key, value))
            .sum();
        let limit = MAX_STATE - FAILED_ROOM;
        if upper <= limit {
            return true;
        }
        let mut writes: BTreeMap<_, _> = changes.collect();
        let mut size = 0;
        for (key, value) in &self.state {
            size += pair_footprint(key, writes.remove(key).unwrap_or(value));
        }
        for (key, value) in writes {
            size += pair_footprint(key, value);
        }
        size <= limit
    }
}

/// The step an agent has out: what it will journal with the worker's answer.
struct Out {
    bytes: usize,
    response: Option<Response>,
    time: i64,
    seed: [u8; 32],
}

pub(crate) struct Agent {
    id: AgentId,
    tenant: TenantId,
    template: Template,
    /// The agent each capability reaches, and its tenant.
    capabilities: BTreeMap<Handle, (AgentId, TenantId)>,
    /// The front event is the one the open invocation handles.
    inbox: VecDeque<Event>,
    /// Of the open invocation.
    history: History,
    /// The host could not establish an outcome. Pause automatic reissue until reconciled.
    uncertain: bool,
    /// Delivered, but not yet run.
    response: Option<Response>,
    /// Boxed, so an idle agent pays only a pointer for it.
    out: Option<Box<Out>>,
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Display for CallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl fmt::Display for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl Template {
    pub fn new(wasm: &[u8]) -> Self {
        // Profile 2 added ceilings on final state and on an invocation's history. Profile 3 no
        // longer counts every request in a history whole. A binding to an earlier profile must
        // never execute under these changed rules.
        let revision = Sha256::new()
            .chain_update(b"colossal/wasmtime-51.0.1/profile-3\0")
            .chain_update(wasm)
            .finalize()
            .into();
        Self(Arc::new(Module {
            wasm: wasm.into(),
            revision,
        }))
    }

    pub(crate) fn wasm(&self) -> &[u8] {
        &self.0.wasm
    }

    pub(crate) fn revision(&self) -> [u8; 32] {
        self.0.revision
    }

    /// Whether both are clones of one template.
    pub(crate) fn is(&self, other: &Template) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for Template {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Template").finish_non_exhaustive()
    }
}

impl Agent {
    pub(crate) fn new(id: AgentId, tenant: TenantId, template: Template) -> Self {
        Self {
            id,
            tenant,
            template,
            capabilities: BTreeMap::new(),
            inbox: VecDeque::new(),
            history: History::default(),
            uncertain: false,
            response: None,
            out: None,
        }
    }

    pub(crate) fn queue(&mut self, event: Event) {
        self.inbox.push_back(event);
    }

    pub(crate) fn grant(&mut self, handle: Handle, target: AgentId, tenant: TenantId) {
        self.capabilities.insert(handle, (target, tenant));
    }

    /// The agent a held capability reaches, and its tenant.
    pub(crate) fn target(&self, handle: Handle) -> Option<(AgentId, TenantId)> {
        self.capabilities.get(&handle).copied()
    }

    /// Applies a journaled step without running any code. If the step ends an invocation, returns
    /// the event it handled and what that writes: if it failed, only that it did.
    pub(crate) fn settle(&mut self, step: Step) -> Option<(Event, State)> {
        self.response = None;
        self.uncertain = false;
        let mut writes = State::new();
        match step.status {
            Status::Waiting => {
                self.history.push(step);
                return None;
            }
            Status::Done => {
                self.history.push(step);
                let steps = mem::take(&mut self.history).into_steps();
                for output in steps.into_iter().flat_map(|step| step.outputs) {
                    if let Output::Put { key, value } = output {
                        writes.insert(key, value);
                    }
                }
            }
            Status::Failed | Status::Refused => {
                self.history = History::default();
                let how = if step.status == Status::Failed {
                    "failed"
                } else {
                    "refused"
                };
                writes.insert(FAILED.into(), format!("{} {how}", step.time));
            }
        }
        let event = self.inbox.pop_front()?;
        // A single burst must not leave a large allocation on every idle agent.
        if self.inbox.is_empty() && self.inbox.capacity() > 16 {
            self.inbox = VecDeque::new();
        }
        Some((event, writes))
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.id, self.tenant, self.template.clone());
    }

    /// Fails unless the agent waits on call `id`.
    pub(crate) fn check_waiting(&self, id: CallId) -> Result<()> {
        if self.open_call() == Some(id) {
            return Ok(());
        }
        Err(Error::NotWaiting {
            agent: self.id,
            call: id,
        })
    }

    /// Starts the agent's next step, if it has input and no step out. `state` reads what the
    /// agent's finished invocations wrote, for the step to start from.
    pub(crate) fn start(&mut self, state: impl FnOnce() -> Result<State>) -> Result<Option<Job>> {
        if self.out.is_some() {
            return Ok(None);
        }
        let response = match self.response.take() {
            Some(response) => Some(response),
            None if self.history.steps().is_empty() && !self.inbox.is_empty() => None,
            None => return Ok(None),
        };
        let time = now()?;
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).map_err(io::Error::other)?;
        let job = self
            .job(state()?, response.clone(), time, seed)
            .expect("an invocation has its event");
        let state: usize = job
            .state
            .iter()
            .map(|(key, value)| pair_footprint(key, value))
            .sum();
        let bytes = state
            + job.event.envelope()
            + self.history_bytes()
            + response.as_ref().map_or(0, Response::len);
        self.out = Some(Box::new(Out {
            bytes,
            response,
            time,
            seed,
        }));
        Ok(Some(job))
    }

    pub(crate) fn job_bytes(&self) -> usize {
        self.out.as_ref().map_or(0, |out| out.bytes)
    }

    /// The job that ran `step`, the agent's next step as journaled, for a worker to run again from
    /// `state`: what the agent's finished invocations had written. `None` if the agent has no
    /// invocation open for the step.
    pub(crate) fn redo(&self, step: &Step, state: State) -> Option<Job> {
        self.job(state, step.response.clone(), step.time, step.seed)
    }

    fn job(
        &self,
        state: State,
        response: Option<Response>,
        time: i64,
        seed: [u8; 32],
    ) -> Option<Job> {
        Some(Job {
            agent: self.id,
            tenant: self.tenant,
            template: self.template.clone(),
            state,
            event: self.inbox.front()?.clone(),
            replay: self.history.steps().to_vec(),
            response,
            time,
            seed,
        })
    }

    /// The step to journal and then settle, from a worker's answer to the step out. An answer to
    /// any other step, such as one started before the node last lost the lead, is `None`.
    pub(crate) fn finish(&mut self, answer: Answer) -> Option<Step> {
        let out = self.out.take_if(|out| out.seed == answer.seed)?;
        let (status, outputs) = self.judge(answer);
        Some(Step {
            response: out.response,
            time: out.time,
            seed: out.seed,
            status,
            outputs,
        })
    }

    /// The outcome the journal keeps of `answer`: a step that breaks the rules fails.
    pub(crate) fn judge(&self, answer: Answer) -> (Status, Vec<Output>) {
        if self.accepts(answer.status, &answer.outputs) {
            (answer.status, answer.outputs)
        } else {
            (Status::Failed, Vec::new())
        }
    }

    /// `step`, the agent's next, as the log holds it.
    pub(crate) fn shorten(&self, step: &Step) -> Ran {
        self.history.shorten(step)
    }

    /// The agent's next step, from the log. `None` if this isn't the agent it ran in.
    pub(crate) fn restore(&self, ran: Ran) -> Option<Step> {
        self.history.restore(ran, self.response().cloned())
    }

    /// Replay uses the same limits even when only this agent's history was requested.
    pub(crate) fn fits_history(&self, step: &Step) -> bool {
        self.history.fits(step)
    }

    pub(crate) fn history_bytes(&self) -> usize {
        self.history.bytes()
    }

    pub(crate) fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub(crate) fn binding(&self) -> (TenantId, [u8; 32]) {
        (self.tenant, self.template.revision())
    }

    /// A snapshot can be taken after delivery, even while its continuation runs.
    pub(crate) fn response(&self) -> Option<&Response> {
        let out = self.out.as_ref();
        self.response.as_ref().or_else(|| out?.response.as_ref())
    }

    pub(crate) fn respond(&mut self, response: Response) {
        self.uncertain = false;
        self.response = Some(response);
    }

    /// Each capability the agent holds: its handle, and the agent it reaches and that agent's
    /// tenant.
    pub(crate) fn capabilities(&self) -> impl Iterator<Item = (Handle, AgentId, TenantId)> {
        let capabilities = self.capabilities.iter();
        capabilities.map(|(&handle, &(target, tenant))| (handle, target, tenant))
    }

    /// The events waiting, the one the open invocation handles first.
    pub(crate) fn inbox(&self) -> impl Iterator<Item = &Event> {
        self.inbox.iter()
    }

    /// The steps the open invocation has journaled.
    pub(crate) fn steps(&self) -> &[Step] {
        self.history.steps()
    }

    pub(crate) fn mark_uncertain(&mut self) {
        self.uncertain = true;
    }

    pub(crate) fn uncertain(&self) -> bool {
        self.uncertain
    }

    pub(crate) fn releasable(&self) -> Option<Call> {
        if self.uncertain {
            None
        } else {
            self.pending_call()
        }
    }

    pub(crate) fn pending_call(&self) -> Option<Call> {
        let (id, request) = self.pending_request()?;
        Some(Call {
            agent: self.id,
            tenant: self.tenant,
            id,
            request: request.to_vec(),
        })
    }

    /// The call that the agent waits on.
    pub(crate) fn open_call(&self) -> Option<CallId> {
        self.pending_request().map(|(id, _)| id)
    }

    fn pending_request(&self) -> Option<(CallId, &[u8])> {
        if self.response.is_some() || self.out.is_some() {
            return None;
        }
        let (seed, request) = self.history.pending()?;
        Some((call_id(seed), request))
    }

    /// Whether a step keeps the rules: a waiting step makes exactly one call and a finished one
    /// none, and messages go only through handles the agent holds.
    fn accepts(&self, status: Status, outputs: &[Output]) -> bool {
        let mut calls = 0;
        for output in outputs {
            match output {
                Output::Call(_) => calls += 1,
                Output::Called(_) => return false,
                Output::Send { to, .. } if !self.capabilities.contains_key(to) => return false,
                Output::Put { .. } | Output::Send { .. } => {}
            }
        }
        match status {
            Status::Waiting => calls == 1,
            Status::Done => calls == 0,
            Status::Failed | Status::Refused => false,
        }
    }
}

/// Nanoseconds since the Unix epoch.
pub(crate) fn now() -> Result<i64> {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(i64::try_from(since_epoch.as_nanos()).map_err(io::Error::other)?)
}

/// Drawn from a stream of the step's seed that `rt.random` never reads, so the agent cannot predict
/// it.
fn call_id(seed: [u8; 32]) -> CallId {
    let mut stream = ChaCha20Rng::from_seed(seed);
    stream.set_stream(1);
    let mut id = [0; 16];
    stream.fill_bytes(&mut id);
    CallId(u128::from_le_bytes(id))
}

#[cfg(test)]
mod tests;
