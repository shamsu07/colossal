//! An agent: its state, its capabilities, its queue of events, and the invocation it has open.
//!
//! An invocation is the steps that handle one event. The live Wasm instance is only a cache: once
//! evicted, it is rebuilt by replaying the open invocation's steps, so a step must replay exactly.
//! It records the time and random seed it saw, and runs on a fixed fuel budget.
//!
//! An agent reaches another only through a capability it was granted (L4). It names one by handle,
//! and a step that uses a handle the agent does not hold fails.

use std::collections::{BTreeMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fmt, io};

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};

use crate::{Error, Result};

#[cfg(test)]
mod cost;
mod guest;

pub use guest::Template;
use guest::{Input, Live};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentId(pub u64);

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

pub(crate) struct Agent {
    id: AgentId,
    template: Template,
    state: State,
    capabilities: BTreeMap<Handle, AgentId>,
    /// The front event is the one the open invocation handles.
    inbox: VecDeque<Vec<u8>>,
    in_flight: Vec<Step>,
    /// Delivered, but not yet run.
    result: Option<Vec<u8>>,
    live: Option<Live>,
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

impl Step {
    pub(crate) fn messages(&self) -> impl Iterator<Item = (Handle, &[u8])> {
        self.outputs.iter().filter_map(|output| match output {
            Output::Send { to, message } => Some((*to, message.as_slice())),
            Output::Put { .. } | Output::Call(_) => None,
        })
    }
}

impl Agent {
    pub(crate) fn new(id: AgentId, template: Template) -> Self {
        Self {
            id,
            template,
            state: State::new(),
            capabilities: BTreeMap::new(),
            inbox: VecDeque::new(),
            in_flight: Vec::new(),
            result: None,
            live: None,
        }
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
        *self = Self::new(self.id, self.template.clone());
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

    /// Runs steps while the agent has input, passing each to `journal` before applying it.
    /// Returns the call the agent is left waiting on, if any.
    ///
    /// A trap fails the invocation and is not an error. An error is the host's fault, and its step
    /// is not journaled.
    pub(crate) fn advance(&mut self, mut journal: impl FnMut(&Step)) -> Result<Option<Call>> {
        let mut stepped = false;
        loop {
            let result = match self.result.take() {
                Some(result) => Some(result),
                None if self.in_flight.is_empty() && !self.inbox.is_empty() => None,
                None => return Ok(self.pending_call().filter(|_| stepped)),
            };
            let step = self.step(result)?;
            journal(&step);
            self.settle(step);
            stepped = true;
        }
    }

    pub(crate) fn evict(&mut self) {
        self.live = None;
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

    fn step(&mut self, result: Option<Vec<u8>>) -> Result<Step> {
        let mut live = match self.live.take() {
            Some(live) => live,
            None => self.rebuild()?,
        };
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let time = i64::try_from(since_epoch.as_nanos()).map_err(io::Error::other)?;
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).map_err(io::Error::other)?;
        let (status, outputs) = match live.run(self.input(result.as_deref()), time, seed) {
            Ok((status, outputs)) if self.holds_every_handle(&outputs) => (status, outputs),
            _ => (Status::Failed, Vec::new()),
        };
        if status == Status::Waiting {
            self.live = Some(live);
        }
        Ok(Step {
            result,
            time,
            seed,
            status,
            outputs,
        })
    }

    fn rebuild(&self) -> Result<Live> {
        let mut live = Live::new(&self.template, &self.state)?;
        for step in &self.in_flight {
            let (status, outputs) =
                live.run(self.input(step.result.as_deref()), step.time, step.seed)?;
            if status != step.status || outputs != step.outputs {
                return Err(Error::Diverged(self.id));
            }
        }
        Ok(live)
    }

    fn holds_every_handle(&self, outputs: &[Output]) -> bool {
        outputs.iter().all(|output| match output {
            Output::Send { to, .. } => self.capabilities.contains_key(to),
            Output::Put { .. } | Output::Call(_) => true,
        })
    }

    fn input<'a>(&'a self, result: Option<&'a [u8]>) -> Input<'a> {
        match result {
            Some(result) => Input::Result(result),
            None => Input::Event(self.inbox.front().expect("an invocation has its event")),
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
    use crate::testing::COUNTER;

    #[test]
    fn replay_that_diverges_from_the_journal_is_an_error() {
        let id = AgentId(1);
        let mut agent = Agent::new(id, Template::new(COUNTER).unwrap());
        agent.queue(b"increment".to_vec());
        agent.advance(|_| ()).unwrap();

        agent.evict();
        agent.in_flight[0].outputs = vec![Output::Call(b"something else".to_vec())];
        let call = agent.pending_call().unwrap();
        agent.deliver(call.id, b"1").unwrap();

        let result = agent.advance(|_| ());
        assert!(matches!(result, Err(Error::Diverged(agent)) if agent == id));
    }
}
