//! A node: its replica of the journal and the agents applied from it.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::{fmt, io, mem};

use raft::eraftpb::Message;

use crate::agent::{Agent, AgentId, Call, Handle, State, Template, TenantId};
use crate::record::{self, Batch, Record};
use crate::replica::Replica;
use crate::worker::Workers;
use crate::{Error, Result};

/// One node of a group: its replica of the journal and the agents applied from it.
pub struct Runtime {
    replica: Replica,
    workers: Workers,
    agents: HashMap<AgentId, Agent>,
    /// Records for agents not added yet.
    parked: HashMap<AgentId, Vec<Record>>,
    /// The last entry the agents reflect. On the serving leader it may not be committed yet.
    applied: u64,
    serving: bool,
    /// The leader's next entry.
    batch: Batch,
    /// Agents that may have input.
    ready: BTreeSet<AgentId>,
    /// Calls held back until their entry, by index, commits.
    waiting: Vec<(u64, Call)>,
    released: Vec<Call>,
    /// Set while a change may write the journal, and left set if it fails.
    stopped: bool,
}

impl Runtime {
    /// Opens node `node` of the group `members`, with its journal at `path`. Recorded agents come
    /// back as they are added again.
    ///
    /// Agents run in `worker`, the `colossal-worker` program, one process for each tenant.
    pub fn open(path: &Path, node: u64, members: &[u64], worker: &Path) -> Result<Self> {
        Ok(Self {
            replica: Replica::open(path, node, members)?,
            workers: Workers::new(worker),
            agents: HashMap::new(),
            parked: HashMap::new(),
            applied: 0,
            serving: false,
            batch: Batch::default(),
            ready: BTreeSet::new(),
            waiting: Vec::new(),
            released: Vec::new(),
            stopped: false,
        })
    }

    /// Adds agent `id`, whose code `tenant` wrote. Every node must add the same agents, with the
    /// same tenants and templates.
    ///
    /// If this node serves and the agent waits on a call, the next run releases the call again,
    /// since no one can know whether it was made.
    pub fn add(&mut self, id: AgentId, tenant: TenantId, template: &Template) -> Result<()> {
        if self.agents.contains_key(&id) {
            return Err(Error::AgentExists(id));
        }
        let mut agent = Agent::new(id, tenant, template.clone());
        for record in self.parked.remove(&id).unwrap_or_default() {
            apply(&mut agent, record);
        }
        if self.serving {
            self.released.extend(agent.pending_call());
            self.ready.insert(id);
        }
        self.agents.insert(id, agent);
        Ok(())
    }

    /// Campaigns to lead. The node serves once it wins and commits an entry of its own term.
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
            node.replica.receive(message)?;
            node.catch_up()
        })
    }

    /// Messages for the caller to deliver to other nodes.
    pub fn take_messages(&mut self) -> Vec<Message> {
        self.replica.take_messages()
    }

    /// Only the serving leader takes input and runs agents. Elsewhere they fail with
    /// [`Error::NotServing`].
    pub fn is_serving(&self) -> bool {
        self.serving
    }

    /// Queues `event` for agent `id`, which may be added later.
    pub fn send(&mut self, id: AgentId, event: &[u8]) -> Result<()> {
        self.check_serving()?;
        self.queue(id, event.to_vec());
        Ok(())
    }

    /// Lets agent `holder` message agent `target`, through the returned handle. Either agent may be
    /// added later. Tell the holder its handle, for example in an event.
    pub fn grant(&mut self, holder: AgentId, target: AgentId) -> Result<Handle> {
        self.check_serving()?;
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let handle = Handle(u64::from_le_bytes(bytes));
        self.batch.append_grant(holder, handle, target);
        self.apply(holder, Record::Grant { handle, target });
        Ok(handle)
    }

    /// Delivers the result of `call`. A late duplicate fails with [`Error::NotWaiting`].
    pub fn resume(&mut self, call: &Call, result: &[u8]) -> Result<()> {
        self.check_serving()?;
        let agent = self
            .agents
            .get_mut(&call.agent)
            .ok_or(Error::NoAgent(call.agent))?;
        agent.deliver(call.id, result)?;
        self.ready.insert(call.agent);
        Ok(())
    }

    /// Runs every agent with input once and proposes their steps as one log entry. Returns the
    /// calls that have committed since the last run.
    ///
    /// Input that arrives during the run, such as a message an agent sends itself, waits for the
    /// next one (see [`Runtime::is_idle`]).
    pub fn run(&mut self) -> Result<Vec<Call>> {
        self.change(Self::run_agents)
    }

    /// Whether the next run has nothing to do.
    pub fn is_idle(&self) -> bool {
        self.ready.is_empty()
    }

    /// The agent's state as of the entries this node has applied, which on the leader may not be
    /// committed yet.
    pub fn state(&self, id: AgentId) -> Option<&State> {
        self.agents.get(&id).map(Agent::state)
    }

    /// Fail-stop: if a change that may write the journal fails, memory may no longer match the
    /// disk, so the node refuses everything until reopened.
    fn change<T>(&mut self, change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        self.stopped = true;
        let value = change(self)?;
        self.stopped = false;
        Ok(value)
    }

    fn check_serving(&self) -> Result<()> {
        if !self.serving {
            return Err(Error::NotServing);
        }
        Ok(())
    }

    fn run_agents(&mut self) -> Result<Vec<Call>> {
        self.check_serving()?;
        let mut ran = BTreeSet::new();
        let mut later = BTreeSet::new();
        let mut calls = Vec::new();
        while let Some(id) = self.ready.pop_first() {
            if !ran.insert(id) {
                later.insert(id);
                continue;
            }
            let agent = self
                .agents
                .get_mut(&id)
                .expect("only added agents get input");
            let tenant = agent.tenant();
            let workers = &mut self.workers;
            let batch = &mut self.batch;
            let mut sent = Vec::new();
            let call = agent.advance(
                |job| workers.run(tenant, job),
                |step| {
                    batch.append_step(id, step);
                    sent.extend(step.messages().map(|(to, message)| (to, message.to_vec())));
                },
            )?;
            calls.extend(call);
            let sent: Vec<_> = sent
                .into_iter()
                .map(|(handle, message)| {
                    let target = agent
                        .target(handle)
                        .expect("the agent held it when it sent");
                    (target, message)
                })
                .collect();
            for (to, message) in sent {
                self.queue(to, message);
            }
        }
        self.ready = later;
        if !self.batch.is_empty() {
            let index = self
                .replica
                .propose(mem::take(&mut self.batch).into_bytes())?;
            self.applied = index;
            self.waiting
                .extend(calls.into_iter().map(|call| (index, call)));
        }
        self.catch_up()?;
        Ok(mem::take(&mut self.released))
    }

    /// Applies newly committed entries and releases calls that have committed.
    ///
    /// A deposed leader first discards what it ran ahead of the log. A new leader releases every
    /// pending call, since it cannot know which ones the old leader released.
    fn catch_up(&mut self) -> Result<()> {
        let mut committed = self.replica.advance()?;
        if self.serving && !self.replica.can_serve() {
            self.reset();
            committed = self.replica.committed_entries()?;
        }
        for entry in committed {
            if entry.index <= self.applied {
                continue;
            }
            for (id, record) in record::decode(&entry.data)? {
                self.apply(id, record);
            }
            self.applied = entry.index;
        }
        if !self.serving && self.replica.can_serve() {
            self.serving = true;
            self.released
                .extend(self.agents.values().filter_map(Agent::pending_call));
            self.ready.extend(self.agents.keys());
        }
        let commit = self.replica.commit_index();
        let committed = self.waiting.extract_if(.., |(index, _)| *index <= commit);
        self.released.extend(committed.map(|(_, call)| call));
        Ok(())
    }

    fn reset(&mut self) {
        for agent in self.agents.values_mut() {
            agent.reset();
        }
        self.parked.clear();
        self.applied = 0;
        self.serving = false;
        self.batch = Batch::default();
        self.ready.clear();
        self.waiting.clear();
        self.released.clear();
    }

    fn queue(&mut self, id: AgentId, event: Vec<u8>) {
        self.batch.append_event(id, &event);
        if self.agents.contains_key(&id) {
            self.ready.insert(id);
        }
        self.apply(id, Record::Event(event));
    }

    fn apply(&mut self, id: AgentId, record: Record) {
        match self.agents.get_mut(&id) {
            Some(agent) => apply(agent, record),
            None => self.parked.entry(id).or_default().push(record),
        }
    }
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runtime")
            .field("serving", &self.serving)
            .field("applied", &self.applied)
            .field("agents", &self.agents.len())
            .finish_non_exhaustive()
    }
}

fn apply(agent: &mut Agent, record: Record) {
    match record {
        Record::Event(event) => agent.queue(event),
        Record::Step(step) => agent.settle(step),
        Record::Grant { handle, target } => agent.grant(handle, target),
    }
}
