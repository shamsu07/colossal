//! Running a partition's history again, offline, to check that each step it journaled reproduces
//! bit-exactly.
//!
//! An agent's state at the start of an invocation is a pure function of the log, so a step needs
//! nothing beyond its agent's code that the history doesn't hold. Replay applies the history from
//! its first entry, as a follower applies the log, and runs each step again in a worker: from the
//! same state, event, earlier steps, time and seed, on the same fuel. Its outcome, held to the
//! same rules, must be the one journaled. A step that differs is reported, not fatal: it
//! points at an agent that isn't deterministic, an engine that changed, or a fault.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use colossal_log::history;

use super::Usage;
use super::apply::apply;
use super::requests::{Requests, digest_of};
use crate::agent::{
    Agent, AgentId, CallId, Event, Output, Ran, Response, State, Status, Template, TenantId,
};
use crate::partition::Partition;
use crate::record::{self, AgentRecord, Record, Settled};
use crate::worker::Workers;
use crate::{Error, Result};

/// What replaying a history found.
#[derive(Debug, Default)]
pub struct Replay {
    /// How many entries the history held, from the first.
    pub entries: u64,
    /// Highest index proven committed by this copy of the journal.
    pub committed: u64,
    /// Last log index, including entries whose commitment this node cannot prove.
    pub last: u64,
    /// How many steps ran again.
    pub steps: u64,
    /// The steps that ran to another outcome than the one journaled, in the order they were
    /// journaled.
    pub diverged: Vec<Divergence>,
    /// The calls that operators settled, in the order they did.
    pub settled: Vec<Settlement>,
    /// The first entry the history lacks, if it has a gap. Nothing after it ran again. It is 1 if
    /// the node deleted its oldest history.
    pub gap: Option<u64>,
}

/// A journaled step that ran again to another outcome.
#[derive(Debug)]
pub struct Divergence {
    pub agent: AgentId,
    /// The log entry that journaled the step.
    pub index: u64,
    journaled: (Status, Vec<Output>),
    replayed: Option<(Status, Vec<Output>)>,
}

/// A call that an operator settled (see [`Client::settle`](crate::Client::settle)).
#[derive(Debug)]
pub struct Settlement {
    pub agent: AgentId,
    /// The log entry that journaled it.
    pub index: u64,
    pub call: CallId,
    /// The operator's id, unless the cluster doesn't authenticate its clients.
    pub by: Option<u64>,
    /// Nanoseconds since the Unix epoch.
    pub time: i64,
    pub response: Response,
}

impl fmt::Display for Divergence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "agent {} in entry {}: journaled {:?}, ",
            self.agent, self.index, self.journaled
        )?;
        match &self.replayed {
            Some(result) => write!(f, "replayed {result:?}"),
            None => f.write_str("could not reproduce the revision or its earlier steps"),
        }
    }
}

/// Runs again, in `workers`, each step of `agents` that the history of `partition` in the journal
/// at `path` holds, and reports those that don't reproduce. Each agent comes with its tenant and
/// code, as [`Runtime::add`](super::Runtime::add) takes them; other agents' steps are left out.
///
/// Reads the journal and its archive without writing, so it can replay a stopped node's journal,
/// or a copy. A node that took a leader's snapshot in place of entries it lacked has a gap in its
/// history there, and replay stops at it, since the snapshot holds the leader's state as it was
/// when sent, not as of the snapshot's last entry. For a node that deleted its oldest history (see
/// [`Node::keep_history`](crate::Node::keep_history)) nothing runs.
pub fn replay(
    path: &Path,
    partition: Partition,
    agents: &[(AgentId, TenantId, Template)],
    workers: &mut Workers,
) -> Result<Replay> {
    let agents = agents.iter().map(|(id, tenant, template)| {
        let agent = Agent::new(*id, *tenant, template.clone());
        (*id, (agent, State::new()))
    });
    let mut replayer = Replayer {
        agents: agents.collect(),
        bindings: HashMap::new(),
        requests: Requests::default(),
        backlog: 0,
        usage: Usage::default(),
        workers,
        found: Replay::default(),
    };
    let history = history(path, partition.depth, partition.prefix, |entry| {
        for record in record::decode(&entry.data)? {
            if let Some((id, record)) = replayer.address(record) {
                replayer.apply(entry.index, id, record)?;
            }
        }
        replayer.found.entries += 1;
        Ok::<_, Error>(())
    })?;
    Ok(Replay {
        gap: history.gap,
        committed: history.committed,
        last: history.last,
        ..replayer.found
    })
}

/// The agents as the history so far left them.
struct Replayer<'a> {
    agents: HashMap<AgentId, (Agent, State)>,
    /// Whose code each agent runs, and which revision of it.
    bindings: HashMap<AgentId, (TenantId, [u8; 32])>,
    requests: Requests,
    /// Only admission needs these two.
    backlog: usize,
    usage: Usage,
    workers: &'a mut Workers,
    found: Replay,
}

impl Replayer<'_> {
    /// The agent that a record is about and what happens to it, if anything does.
    fn address(&mut self, record: Record) -> Option<(AgentId, AgentRecord)> {
        match record {
            Record::Agent(id, record) => Some((id, record)),
            Record::Binding(id, tenant, revision) => {
                self.bindings.insert(id, (tenant, revision));
                None
            }
            Record::Received { agent, event, .. } => Some((agent, AgentRecord::Event(event))),
            Record::Input {
                request,
                agent,
                event,
            } => {
                let is_new = self.requests.take(request, digest_of(agent, &event), None);
                is_new.then_some((agent, AgentRecord::Event(Event::Message(event))))
            }
            Record::Request {
                request,
                digest,
                handle,
            } => {
                self.requests.take(request, digest, handle);
                None
            }
            Record::Sent { .. }
            | Record::Refused { .. }
            | Record::Acked { .. }
            | Record::Channel(_) => None,
        }
    }

    /// Applies what entry `index` holds for agent `id`, and first runs a step again.
    fn apply(&mut self, index: u64, id: AgentId, record: AgentRecord) -> Result<()> {
        if let AgentRecord::Ran(ran) | AgentRecord::Rejected(ran) = &record {
            self.run_again(index, id, ran)?;
        }
        let Some((agent, state)) = self.agents.get_mut(&id) else {
            return Ok(());
        };
        if let AgentRecord::Settled(Settled { by, time, response }) = &record
            && let Some(call) = agent.open_call()
        {
            self.found.settled.push(Settlement {
                agent: id,
                index,
                call,
                by: *by,
                time: *time,
                response: response.clone(),
            });
        }
        state.extend(apply(agent, record, &mut self.backlog, &mut self.usage));
        Ok(())
    }

    fn run_again(&mut self, index: u64, id: AgentId, ran: &Ran) -> Result<()> {
        let Some((agent, state)) = self.agents.get(&id) else {
            return Ok(());
        };
        let idle = || Error::Corrupt(format!("journal: entry {index} runs an idle agent"));
        let step = agent.restore(ran.clone()).ok_or_else(idle)?;
        let job = agent.redo(&step, state.clone()).ok_or_else(idle)?;
        let mut replayed = None;
        if self.bindings.get(&id) == Some(&agent.binding()) {
            self.found.steps += 1;
            match self.workers.run(job) {
                Ok(answer) => replayed = Some(agent.judge(answer)),
                Err(Error::Diverged(_)) => {}
                Err(err) => return Err(err),
            }
        }
        let journaled = (step.status, step.outputs);
        if replayed.as_ref() != Some(&journaled) {
            self.found.diverged.push(Divergence {
                agent: id,
                index,
                journaled,
                replayed,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::RequestId;

    #[test]
    fn an_input_that_was_journaled_twice_happens_once() {
        let mut workers = Workers::new(Path::new("never started"));
        let mut replayer = Replayer {
            agents: HashMap::new(),
            bindings: HashMap::new(),
            requests: Requests::default(),
            backlog: 0,
            usage: Usage::default(),
            workers: &mut workers,
            found: Replay::default(),
        };
        let input = |request| Record::Input {
            request: RequestId(request),
            agent: AgentId(1),
            event: b"increment".to_vec(),
        };
        assert!(replayer.address(input(1)).is_some());
        assert!(replayer.address(input(1)).is_none());
        assert!(replayer.address(input(2)).is_some());
    }
}
