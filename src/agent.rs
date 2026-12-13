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

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fmt, io};

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use sha2::{Digest, Sha256};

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

// Together with one event and one result, these fit a 64 MiB worker request.
pub(crate) const MAX_STATE: usize = 16 << 20;
const MAX_HISTORY: usize = 16 << 20;
const MAX_STEPS: usize = 64;
pub(crate) const MAX_OUTPUTS: usize = 4096;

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
    /// What the event takes of memory while it waits.
    pub(crate) fn footprint(&self) -> usize {
        let (Self::Message(message) | Self::Bounced { message, .. }) = self;
        footprint(message)
    }

    pub(crate) fn envelope(&self) -> usize {
        self.footprint() + ROUTING_BYTES
    }
}

/// A fixed charge for the envelope, so a compiler's enum layout cannot change a tenant's
/// available credit across replicas. Covers the handle and a three-word byte buffer.
const EVENT_OVERHEAD: usize = 32;
pub(crate) const ROUTING_BYTES: usize = 96;

/// The backlog charge for `message` while it waits as an event or as mail.
pub(crate) fn footprint(message: &[u8]) -> usize {
    EVENT_OVERHEAD + message.len()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Waiting,
    /// Commits the invocation's writes.
    Done,
    /// A trap. Discards the invocation's writes.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    /// `None` for the step that opens an invocation: its event is journaled when queued.
    pub(crate) result: Option<Vec<u8>>,
    /// Nanoseconds since the Unix epoch.
    pub(crate) time: i64,
    pub(crate) seed: [u8; 32],
    pub(crate) status: Status,
    pub(crate) outputs: Vec<Output>,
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
    pub(crate) result: Option<Vec<u8>>,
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
                Output::Call(_) | Output::Send { .. } => None,
            });
        // Only build an overlay near the limit, where replacements can make room.
        let upper: usize = self
            .state
            .iter()
            .chain(changes.clone())
            .map(|(key, value)| 64 + key.len() + value.len())
            .sum();
        if upper <= MAX_STATE {
            return true;
        }
        let mut writes: BTreeMap<_, _> = changes.collect();
        let mut size = 0;
        for (key, value) in &self.state {
            size += 64 + key.len() + writes.remove(key).unwrap_or(value).len();
        }
        for (key, value) in writes {
            size += 64 + key.len() + value.len();
        }
        size <= MAX_STATE
    }
}

/// The step an agent has out: what it will journal with the worker's answer.
struct Out {
    bytes: usize,
    result: Option<Vec<u8>>,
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
    in_flight: Vec<Step>,
    /// A gateway could not establish an outcome. Pause automatic reissue until reconciled.
    uncertain: bool,
    /// Delivered, but not yet run.
    result: Option<Vec<u8>>,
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
        // Profile 2 adds final state and invocation history ceilings.
        // A previous binding must never execute under these changed rules.
        let revision = Sha256::new()
            .chain_update(b"colossal/wasmtime-51.0.1/profile-2\0")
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

impl Step {
    pub(crate) fn footprint(&self) -> usize {
        let mut bytes = 128 + self.result.as_ref().map_or(0, Vec::len);
        for output in &self.outputs {
            bytes += 64
                + match output {
                    Output::Put { key, value } => key.len() + value.len(),
                    Output::Send { message, .. } | Output::Call(message) => message.len(),
                };
        }
        bytes
    }

    pub(crate) fn abort(mut self) -> Self {
        self.status = Status::Failed;
        self.outputs = Vec::new();
        self
    }

    pub(crate) fn messages(&self) -> impl Iterator<Item = (Handle, &[u8])> {
        self.outputs.iter().filter_map(|output| match output {
            Output::Send { to, message } => Some((*to, message.as_slice())),
            Output::Put { .. } | Output::Call(_) => None,
        })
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
            in_flight: Vec::new(),
            uncertain: false,
            result: None,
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
    /// the event it handled and what it wrote, which is nothing unless it finished.
    pub(crate) fn settle(&mut self, step: Step) -> Option<(Event, State)> {
        self.result = None;
        self.uncertain = false;
        let mut writes = State::new();
        match step.status {
            Status::Waiting => {
                self.in_flight.push(step);
                return None;
            }
            Status::Done => {
                self.in_flight.push(step);
                for output in self.in_flight.drain(..).flat_map(|step| step.outputs) {
                    if let Output::Put { key, value } = output {
                        writes.insert(key, value);
                    }
                }
            }
            Status::Failed => self.in_flight.clear(),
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

    pub(crate) fn deliver(&mut self, id: CallId, result: &[u8], room: usize) -> Result<()> {
        // A late answer never needs space. Do not keep retrying it under pressure.
        if self
            .pending_request()
            .is_none_or(|(pending, _)| pending != id)
        {
            return Err(Error::NotWaiting {
                agent: self.id,
                call: id,
            });
        }
        if result.len() > room {
            return Err(Error::Busy);
        }
        self.restore_response(result.to_vec());
        Ok(())
    }

    /// Starts the agent's next step, if it has input and no step out. `state` reads what the
    /// agent's finished invocations wrote, for the step to start from.
    pub(crate) fn start(&mut self, state: impl FnOnce() -> Result<State>) -> Result<Option<Job>> {
        if self.out.is_some() {
            return Ok(None);
        }
        let result = match self.result.take() {
            Some(result) => Some(result),
            None if self.in_flight.is_empty() && !self.inbox.is_empty() => None,
            None => return Ok(None),
        };
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let time = i64::try_from(since_epoch.as_nanos()).map_err(io::Error::other)?;
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).map_err(io::Error::other)?;
        let job = self
            .job(state()?, result.clone(), time, seed)
            .expect("an invocation has its event");
        let state: usize = job
            .state
            .iter()
            .map(|(key, value)| 64 + key.len() + value.len())
            .sum();
        let bytes = state
            + job.event.envelope()
            + self.history_bytes()
            + result.as_ref().map_or(0, Vec::len);
        self.out = Some(Box::new(Out {
            bytes,
            result,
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
        self.job(state, step.result.clone(), step.time, step.seed)
    }

    fn job(&self, state: State, result: Option<Vec<u8>>, time: i64, seed: [u8; 32]) -> Option<Job> {
        Some(Job {
            agent: self.id,
            tenant: self.tenant,
            template: self.template.clone(),
            state,
            event: self.inbox.front()?.clone(),
            replay: self.in_flight.clone(),
            result,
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
            result: out.result,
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

    /// A wait must leave one more step for the result. Replay uses the same limits
    /// even when only this agent's history was requested.
    pub(crate) fn fits_history(&self, step: &Step) -> bool {
        self.in_flight.len() + 1 < MAX_STEPS
            && self.history_bytes() + step.footprint() <= MAX_HISTORY
    }

    pub(crate) fn history_bytes(&self) -> usize {
        self.in_flight.iter().map(Step::footprint).sum()
    }

    pub(crate) fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub(crate) fn binding(&self) -> (TenantId, [u8; 32]) {
        (self.tenant, self.template.revision())
    }

    /// A snapshot can be taken after delivery, even while its continuation runs.
    pub(crate) fn response(&self) -> Option<&[u8]> {
        self.result
            .as_deref()
            .or_else(|| self.out.as_ref()?.result.as_deref())
    }

    pub(crate) fn restore_response(&mut self, result: Vec<u8>) {
        self.uncertain = false;
        self.result = Some(result);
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
    pub(crate) fn in_flight(&self) -> &[Step] {
        &self.in_flight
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

    fn pending_request(&self) -> Option<(CallId, &[u8])> {
        if self.result.is_some() || self.out.is_some() {
            return None;
        }
        let step = self.in_flight.last()?;
        let request = step.outputs.iter().find_map(|output| match output {
            Output::Call(request) => Some(request),
            Output::Put { .. } | Output::Send { .. } => None,
        })?;
        Some((call_id(step.seed), request))
    }

    /// Whether a step keeps the rules: a waiting step makes exactly one call and a finished one
    /// none, and messages go only through handles the agent holds.
    fn accepts(&self, status: Status, outputs: &[Output]) -> bool {
        let mut calls = 0;
        for output in outputs {
            match output {
                Output::Call(_) => calls += 1,
                Output::Send { to, .. } if !self.capabilities.contains_key(to) => return false,
                Output::Put { .. } | Output::Send { .. } => {}
            }
        }
        match status {
            Status::Waiting => calls == 1,
            Status::Done => calls == 0,
            Status::Failed => false,
        }
    }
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
mod tests {
    use super::*;

    #[test]
    fn a_profile_one_binding_cannot_run_with_different_limits() {
        let old: [u8; 32] = Sha256::new()
            .chain_update(b"colossal/wasmtime-51.0.1/profile-1\0")
            .chain_update(b"module")
            .finalize()
            .into();
        assert_ne!(Template::new(b"module").revision(), old);
    }

    fn agent() -> Agent {
        let mut agent = Agent::new(AgentId(1), TenantId(1), Template::new(b""));
        agent.grant(Handle(7), AgentId(2), TenantId(2));
        agent.queue(Event::Message(b"go".to_vec()));
        agent
    }

    #[test]
    fn a_wait_cannot_grow_history_past_the_worker_request_budget() {
        let mut agent = agent();
        let step = Step {
            result: None,
            time: 0,
            seed: [0; 32],
            status: Status::Waiting,
            outputs: vec![Output::Call(vec![0; 8 << 20])],
        };
        assert!(agent.fits_history(&step));
        agent.settle(step);
        let call = agent.pending_call().unwrap();
        agent.deliver(call.id, &vec![0; 8 << 20], 8 << 20).unwrap();
        let job = agent.start(|| Ok(State::new())).unwrap().unwrap();
        let answer = job.answer(Status::Waiting, vec![Output::Call(vec![])]);
        let step = agent.finish(answer).unwrap();
        assert!(!agent.fits_history(&step));
    }

    #[test]
    fn the_state_limit_counts_replacements_once() {
        let mut agent = agent();
        let value = "x".repeat(MAX_STATE - 65);
        let job = agent
            .start(|| Ok(State::from([("a".into(), value)])))
            .unwrap()
            .unwrap();
        let put = |key: &str| Output::Put {
            key: key.into(),
            value: "ok".into(),
        };
        let rejected = job.answer(Status::Done, vec![put("b")]);
        assert_eq!(rejected.status, Status::Failed);
        assert!(rejected.outputs.is_empty());
        assert_eq!(
            job.answer(Status::Done, vec![put("a"), put("b")]).status,
            Status::Done
        );
    }

    #[test]
    fn a_step_that_breaks_the_rules_fails() {
        let call = || Output::Call(b"amount".to_vec());
        let send = |to| Output::Send {
            to: Handle(to),
            message: b"hi".to_vec(),
        };
        let cases = [
            (Status::Waiting, vec![call()], Status::Waiting),
            (Status::Done, vec![send(7)], Status::Done),
            (Status::Done, vec![send(8)], Status::Failed),
            (Status::Waiting, vec![], Status::Failed),
            (Status::Waiting, vec![call(), call()], Status::Failed),
            (Status::Done, vec![call()], Status::Failed),
        ];
        for (status, outputs, journaled) in cases {
            let case = format!("{status:?} {outputs:?}");
            let mut agent = agent();
            let job = agent.start(|| Ok(State::new())).unwrap().unwrap();
            let step = agent.finish(job.answer(status, outputs)).unwrap();
            assert_eq!(step.status, journaled, "{case}");
        }
    }

    #[test]
    fn an_agent_takes_an_answer_only_for_its_one_step_out() {
        let mut agent = agent();
        agent.queue(Event::Message(b"later".to_vec()));
        let job = agent.start(|| Ok(State::new())).unwrap().unwrap();
        assert!(
            agent.start(|| Ok(State::new())).unwrap().is_none(),
            "one step out at a time"
        );

        let mut stale = job.answer(Status::Done, Vec::new());
        stale.seed[0] ^= 1;
        assert!(agent.finish(stale).is_none());
        let step = agent.finish(job.answer(Status::Done, Vec::new())).unwrap();
        assert!(
            agent.finish(job.answer(Status::Done, Vec::new())).is_none(),
            "answered once"
        );
        agent.settle(step);
        assert_eq!(
            agent.start(|| Ok(State::new())).unwrap().unwrap().event,
            Event::Message(b"later".to_vec())
        );
    }

    #[test]
    fn a_resumed_step_replays_the_invocation_so_far() {
        let mut agent = agent();
        let job = agent.start(|| Ok(State::new())).unwrap().unwrap();
        let calls_out = job.answer(Status::Waiting, vec![Output::Call(b"amount".to_vec())]);
        let step = agent.finish(calls_out).unwrap();
        agent.settle(step);
        let call = agent.pending_call().unwrap();
        agent.deliver(call.id, b"1", 1).unwrap();

        let job = agent.start(|| Ok(State::new())).unwrap().unwrap();
        assert_eq!(job.event, Event::Message(b"go".to_vec()));
        assert_eq!(job.replay.len(), 1);
        assert_eq!(job.result.as_deref(), Some(&b"1"[..]));
        assert!(
            matches!(
                agent.deliver(call.id, b"1", 0),
                Err(Error::NotWaiting { .. })
            ),
            "a repeated result can't run the step again"
        );
        let step = agent.finish(job.answer(Status::Done, Vec::new())).unwrap();
        agent.settle(step);
        assert!(agent.pending_call().is_none());
    }
}
