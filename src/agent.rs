//! An agent: its state, its capabilities, its queue of events, and the invocation it has open.
//!
//! An invocation is the steps that handle one event. The agent never runs its own code: it hands
//! each step to a worker as a [`Job`], which replays the invocation's earlier steps on a fresh
//! instance and then runs the new one. So a step must replay exactly: it records the time and
//! random seed it saw, and runs on a fixed fuel budget.
//!
//! Nothing a worker returns is trusted: a step that breaks the rules fails. One of them is that an
//! agent reaches another only through a capability it was granted (L4), which it names by handle.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fmt, io};

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentId(pub u64);

/// Whoever wrote an agent's code. Each tenant's agents run in a worker process of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TenantId(pub u64);

/// An agent's Wasm code. Only workers compile it, so the node never handles it as code. Clones
/// share it.
#[derive(Clone)]
pub struct Template(Arc<[u8]>);

/// Random, and the same each time the call is released, so a server can deduplicate on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallId(pub u128);

/// How an agent names a capability it holds. Handles are random and local to their holder, so
/// one says nothing about any other agent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Handle(pub u64);

pub type State = BTreeMap<String, String>;

/// An external call an agent waits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub agent: AgentId,
    pub id: CallId,
    pub request: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Waiting,
    /// Commits the invocation's writes.
    Done,
    /// A trap. Discards the invocation's writes.
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Step {
    /// `None` for the step that opens an invocation: its event is journaled when queued.
    pub(crate) result: Option<Vec<u8>>,
    /// Nanoseconds since the Unix epoch.
    pub(crate) time: i64,
    pub(crate) seed: [u8; 32],
    pub(crate) status: Status,
    pub(crate) outputs: Vec<Output>,
}

/// What a worker needs to run an agent's next step.
#[derive(Debug)]
pub(crate) struct Job<'a> {
    pub(crate) template: &'a Template,
    /// As of the start of the invocation.
    pub(crate) state: &'a State,
    /// The event the invocation handles.
    pub(crate) event: &'a [u8],
    /// The invocation's steps so far, which the worker runs again first.
    pub(crate) replay: &'a [Step],
    /// The input of the new step: `None` for the event.
    pub(crate) result: Option<&'a [u8]>,
    pub(crate) time: i64,
    pub(crate) seed: [u8; 32],
}

pub(crate) struct Agent {
    id: AgentId,
    tenant: TenantId,
    template: Template,
    state: State,
    capabilities: BTreeMap<Handle, AgentId>,
    /// The front event is the one the open invocation handles.
    inbox: VecDeque<Vec<u8>>,
    in_flight: Vec<Step>,
    /// Delivered, but not yet run.
    result: Option<Vec<u8>>,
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
        Self(wasm.into())
    }

    pub(crate) fn wasm(&self) -> &[u8] {
        &self.0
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
            state: State::new(),
            capabilities: BTreeMap::new(),
            inbox: VecDeque::new(),
            in_flight: Vec::new(),
            result: None,
        }
    }

    pub(crate) fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub(crate) fn queue(&mut self, event: Vec<u8>) {
        self.inbox.push_back(event);
    }

    pub(crate) fn grant(&mut self, handle: Handle, target: AgentId) {
        self.capabilities.insert(handle, target);
    }

    /// The agent a held capability reaches.
    pub(crate) fn target(&self, handle: Handle) -> Option<AgentId> {
        self.capabilities.get(&handle).copied()
    }

    /// Applies a journaled step without running any code.
    pub(crate) fn settle(&mut self, step: Step) {
        match step.status {
            Status::Waiting => {
                self.in_flight.push(step);
                return;
            }
            Status::Done => {
                self.in_flight.push(step);
                for output in self.in_flight.drain(..).flat_map(|step| step.outputs) {
                    if let Output::Put { key, value } = output {
                        self.state.insert(key, value);
                    }
                }
            }
            Status::Failed => self.in_flight.clear(),
        }
        self.inbox.pop_front();
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.id, self.tenant, self.template.clone());
    }

    pub(crate) fn deliver(&mut self, id: CallId, result: &[u8]) -> Result<()> {
        if self.result.is_some() || self.pending_call().is_none_or(|call| call.id != id) {
            return Err(Error::NotWaiting {
                agent: self.id,
                call: id,
            });
        }
        self.result = Some(result.to_vec());
        Ok(())
    }

    /// Runs steps through `run` while the agent has input, passing each to `journal` before
    /// applying it. Returns the call the agent is left waiting on, if any.
    ///
    /// An error from `run` is the host's fault, and its step is not journaled.
    pub(crate) fn advance(
        &mut self,
        mut run: impl FnMut(&Job<'_>) -> Result<(Status, Vec<Output>)>,
        mut journal: impl FnMut(&Step),
    ) -> Result<Option<Call>> {
        let mut stepped = false;
        loop {
            let result = match self.result.take() {
                Some(result) => Some(result),
                None if self.in_flight.is_empty() && !self.inbox.is_empty() => None,
                None => return Ok(self.pending_call().filter(|_| stepped)),
            };
            let step = self.step(result, &mut run)?;
            journal(&step);
            self.settle(step);
            stepped = true;
        }
    }

    pub(crate) fn state(&self) -> &State {
        &self.state
    }

    pub(crate) fn pending_call(&self) -> Option<Call> {
        let step = self.in_flight.last()?;
        let request = step.outputs.iter().find_map(|output| match output {
            Output::Call(request) => Some(request),
            Output::Put { .. } | Output::Send { .. } => None,
        })?;
        Some(Call {
            agent: self.id,
            id: call_id(step.seed),
            request: request.clone(),
        })
    }

    fn step(
        &self,
        result: Option<Vec<u8>>,
        run: &mut impl FnMut(&Job<'_>) -> Result<(Status, Vec<Output>)>,
    ) -> Result<Step> {
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let time = i64::try_from(since_epoch.as_nanos()).map_err(io::Error::other)?;
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).map_err(io::Error::other)?;
        let job = Job {
            template: &self.template,
            state: &self.state,
            event: self.inbox.front().expect("an invocation has its event"),
            replay: &self.in_flight,
            result: result.as_deref(),
            time,
            seed,
        };
        let (status, outputs) = match run(&job)? {
            (status, outputs) if self.accepts(status, &outputs) => (status, outputs),
            _ => (Status::Failed, Vec::new()),
        };
        Ok(Step {
            result,
            time,
            seed,
            status,
            outputs,
        })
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

    fn agent() -> Agent {
        let mut agent = Agent::new(AgentId(1), TenantId(1), Template::new(b""));
        agent.grant(Handle(7), AgentId(2));
        agent.queue(b"go".to_vec());
        agent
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
            let mut outputs = Some(outputs);
            let mut steps = Vec::new();
            agent()
                .advance(
                    |_| Ok((status, outputs.take().unwrap())),
                    |step| steps.push(step.status),
                )
                .unwrap();
            assert_eq!(steps, [journaled], "{case}");
        }
    }

    #[test]
    fn a_resumed_step_replays_the_invocation_so_far() {
        let mut agent = agent();
        let calls_out = |_: &Job<'_>| Ok((Status::Waiting, vec![Output::Call(b"amount".to_vec())]));
        agent.advance(calls_out, |_| ()).unwrap();
        let call = agent.pending_call().unwrap();
        agent.deliver(call.id, b"1").unwrap();

        let resume = |job: &Job<'_>| {
            assert_eq!(job.event, b"go");
            assert_eq!(job.replay.len(), 1);
            assert_eq!(job.result, Some(&b"1"[..]));
            Ok((Status::Done, Vec::new()))
        };
        agent.advance(resume, |_| ()).unwrap();
        assert!(agent.pending_call().is_none());
    }
}
