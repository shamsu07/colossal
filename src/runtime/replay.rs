//! Running a partition's history again, offline, to check that each step it journaled reproduces
//! bit-exactly (L7-D1, G7.2).
//!
//! An agent's state at the start of an invocation is a pure function of the log, so a step needs
//! nothing beyond its agent's code that the history doesn't hold. Replay applies the history from
//! its first entry, as a follower applies the log, and runs each step again in a worker: from the
//! same state, event, earlier steps, time and seed, on the same fuel. Its outcome, held to the
//! same rules, must be the one journaled. A step that differs is reported, not fatal (L7-D1): it
//! points at an agent that isn't deterministic, an engine that changed, or a fault (L2-D3).

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use super::Usage;
use super::apply::apply;
use super::requests::{Requests, digest_of};
use crate::agent::{
    Agent, AgentId, CallId, Event, Output, Response, State, Status, Template, TenantId,
};
use crate::journal;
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
    let mut agents: HashMap<_, _> = agents.collect();
    let mut requests = Requests::default();
    // Only admission needs these.
    let (mut backlog, mut usage) = (0, Usage::default());
    let mut replay = Replay::default();
    let mut bindings = HashMap::new();
    let history = journal::history(path, partition.depth, partition.prefix, |entry| {
        for record in record::decode(&entry.data)? {
            let (id, record) = match record {
                Record::Agent(id, record) => (id, record),
                Record::Binding(id, tenant, revision) => {
                    bindings.insert(id, (tenant, revision));
                    continue;
                }
                Record::Received { agent, event, .. } => (agent, AgentRecord::Event(event)),
                Record::Input {
                    request,
                    agent,
                    event,
                } => {
                    if !requests.take(request, digest_of(agent, &event), None) {
                        continue;
                    }
                    (agent, AgentRecord::Event(Event::Message(event)))
                }
                Record::Request {
                    request,
                    digest,
                    handle,
                } => {
                    requests.take(request, digest, handle);
                    continue;
                }
                Record::Sent { .. }
                | Record::Refused { .. }
                | Record::Acked { .. }
                | Record::Channel(_) => continue,
            };
            let Some((agent, state)) = agents.get_mut(&id) else {
                continue;
            };
            if let AgentRecord::Ran(ran) | AgentRecord::Rejected(ran) = &record {
                let idle =
                    || Error::Corrupt(format!("journal: entry {} runs an idle agent", entry.index));
                let step = agent.restore(ran.clone()).ok_or_else(idle)?;
                let job = agent.redo(&step, state.clone()).ok_or_else(idle)?;
                let replayed = if bindings.get(&id) == Some(&agent.binding()) {
                    replay.steps += 1;
                    match workers.run(job) {
                        Ok(answer) => Some(agent.judge(answer)),
                        Err(Error::Diverged(_)) => None,
                        Err(err) => return Err(err),
                    }
                } else {
                    None
                };
                if replayed.as_ref().is_none_or(|(status, outputs)| {
                    (*status, outputs) != (step.status, &step.outputs)
                }) {
                    replay.diverged.push(Divergence {
                        agent: id,
                        index: entry.index,
                        journaled: (step.status, step.outputs),
                        replayed,
                    });
                }
            }
            if let AgentRecord::Settled(Settled { by, time, response }) = &record
                && let Some(call) = agent.open_call()
            {
                replay.settled.push(Settlement {
                    agent: id,
                    index: entry.index,
                    call,
                    by: *by,
                    time: *time,
                    response: response.clone(),
                });
            }
            state.extend(apply(agent, record, &mut backlog, &mut usage));
        }
        replay.entries += 1;
        Ok(())
    })?;
    replay.gap = history.gap;
    replay.committed = history.committed;
    replay.last = history.last;
    Ok(replay)
}
