//! A node: its replica of the journal and the agents applied from it.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::{fmt, io, mem};

use raft::eraftpb::Message;

use crate::agent::{Agent, AgentId, Call, Handle, State, Template};
use crate::record::{self, Batch, Record};
use crate::replica::Replica;
use crate::{Error, Result};

/// One node of a group: its replica of the journal and the agents applied from it.
pub struct Runtime {
    replica: Replica,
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
    pub fn open(path: &Path, node: u64, members: &[u64]) -> Result<Self> {
        Ok(Self {
            replica: Replica::open(path, node, members)?,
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

    /// Adds agent `id`. Every node must add the same agents with the same templates.
    ///
    /// If this node serves and the agent waits on a call, the next run releases the call again,
    /// since no one can know whether it was made.
    pub fn add(&mut self, id: AgentId, template: &Template) -> Result<()> {
        if self.agents.contains_key(&id) {
            return Err(Error::AgentExists(id));
        }
        let mut agent = Agent::new(id, template.clone());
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
    /// next one (see [`Runtime::is_idle`]). Waiting agents are evicted, on the bet that a call
    /// outlasts a replay.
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
            let batch = &mut self.batch;
            let mut sent = Vec::new();
            let call = agent.advance(|step| {
                batch.append_step(id, step);
                sent.extend(step.messages().map(|(to, message)| (to, message.to_vec())));
            })?;
            if let Some(call) = call {
                calls.push(call);
                agent.evict();
            }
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::testing::{COUNTER, lone_node};

    /// A lone leader with `agents` as agents 1, 2, ….
    fn open(path: &Path, agents: &[&[u8]]) -> Runtime {
        let mut runtime = lone_node(path);
        for (id, wasm) in (1..).zip(agents) {
            let template = Template::new(wasm).unwrap();
            runtime.add(AgentId(id), &template).unwrap();
        }
        runtime
    }

    fn count(runtime: &Runtime, id: AgentId) -> Option<&str> {
        runtime.state(id)?.get("count").map(String::as_str)
    }

    /// Runs `runtime`, expecting one call: agent `id` asking for an amount.
    fn amount_call(runtime: &mut Runtime, id: AgentId) -> Call {
        let mut calls = runtime.run().unwrap();
        assert_eq!(calls.len(), 1);
        let call = calls.remove(0);
        assert_eq!((call.agent, call.request.as_slice()), (id, &b"amount"[..]));
        call
    }

    /// Nodes 1 to 3, each with the counter as agent 1, and a network that carries messages only
    /// when the test says so.
    struct Cluster {
        dir: tempfile::TempDir,
        template: Template,
        nodes: BTreeMap<u64, Runtime>,
    }

    impl Cluster {
        fn new() -> Self {
            let mut cluster = Self {
                dir: tempfile::tempdir().unwrap(),
                template: Template::new(COUNTER).unwrap(),
                nodes: BTreeMap::new(),
            };
            for id in 1..=3 {
                cluster.start(id);
            }
            cluster
        }

        /// Starts node `id`, or restarts it from its journal.
        fn start(&mut self, id: u64) {
            let path = self.dir.path().join(format!("node{id}"));
            let mut node = Runtime::open(&path, id, &[1, 2, 3]).unwrap();
            node.add(AgentId(1), &self.template).unwrap();
            self.nodes.insert(id, node);
        }

        fn node(&mut self, id: u64) -> &mut Runtime {
            self.nodes.get_mut(&id).unwrap()
        }

        /// Delivers one round of messages over the links `link` allows, losing the rest. Returns
        /// whether any were sent.
        fn round(&mut self, link: impl Fn(u64, u64) -> bool) -> bool {
            let sent: Vec<Message> = self
                .nodes
                .values_mut()
                .flat_map(Runtime::take_messages)
                .collect();
            let any = !sent.is_empty();
            for message in sent {
                if link(message.from, message.to)
                    && let Some(node) = self.nodes.get_mut(&message.to)
                {
                    node.receive(message).unwrap();
                }
            }
            any
        }

        fn settle(&mut self, link: impl Fn(u64, u64) -> bool) {
            while self.round(&link) {}
        }
    }

    fn all(_: u64, _: u64) -> bool {
        true
    }

    /// An agent that forwards every event to agent `to`.
    /// Forwards each event through the handle in its first 8 bytes.
    fn relay() -> Vec<u8> {
        wat::parse_str(
            r#"(module
                (import "rt" "send" (func $send (param i64 i32 i32)))
                (memory (export "memory") 1)
                (global $len (mut i32) (i32.const 0))
                (func (export "agent_buffer") (param $len i32) (result i32)
                    (global.set $len (local.get $len))
                    (i32.const 0))
                (func (export "agent_step") (result i32)
                    (call $send (i64.load (i32.const 1)) (i32.const 1)
                        (i32.sub (global.get $len) (i32.const 1)))
                    (i32.const 1)))"#,
        )
        .unwrap()
    }

    fn forward(handle: Handle, message: &[u8]) -> Vec<u8> {
        [&handle.0.to_le_bytes(), message].concat()
    }

    #[test]
    fn increments_queue_behind_the_open_invocation() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = open(&dir.path().join("journal"), &[COUNTER]);
        runtime.send(AgentId(1), b"increment").unwrap();
        runtime.send(AgentId(1), b"increment").unwrap();

        let first = amount_call(&mut runtime, AgentId(1));
        runtime.resume(&first, b"1").unwrap();
        let second = amount_call(&mut runtime, AgentId(1));
        assert_ne!(first.id, second.id);
        assert!(
            matches!(runtime.resume(&first, b"1"), Err(Error::NotWaiting { .. })),
            "a late duplicate answer is refused"
        );
        runtime.resume(&second, b"1").unwrap();
        assert!(runtime.run().unwrap().is_empty());

        assert_eq!(count(&runtime, AgentId(1)), Some("2"));
        assert!(
            runtime.resume(&second, b"1").is_err(),
            "nothing waits for a result"
        );
    }

    #[test]
    fn restart_while_waiting_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = open(&path, &[COUNTER]);
        runtime.send(AgentId(1), b"increment").unwrap();
        runtime.send(AgentId(1), b"increment").unwrap();

        let mut calls = runtime.run().unwrap();
        while !calls.is_empty() {
            // Crash before the answer: the restart must release the same call.
            runtime = open(&path, &[COUNTER]);
            assert_eq!(runtime.run().unwrap(), calls);
            runtime.resume(&calls[0], b"1").unwrap();
            calls = runtime.run().unwrap();
        }
        assert_eq!(count(&open(&path, &[COUNTER]), AgentId(1)), Some("2"));
    }

    #[test]
    fn a_step_journals_its_event_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = open(&path, &[COUNTER]);
        let event = vec![b'x'; 10_000];
        runtime.send(AgentId(1), &event).unwrap();
        amount_call(&mut runtime, AgentId(1));

        // G2.1: a step journals at most its input and outputs, plus 256 bytes.
        let bytes = fs::metadata(&path).unwrap().len();
        let budget = event.len() + b"amount".len() + 256;
        assert!(bytes <= budget as u64, "{bytes} bytes");
    }

    #[test]
    fn trap_fails_the_invocation_and_the_next_one_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = open(&path, &[COUNTER]);
        runtime.send(AgentId(1), b"increment").unwrap();
        runtime.send(AgentId(1), b"increment").unwrap();
        let call = amount_call(&mut runtime, AgentId(1));

        // Not a number, so the agent traps.
        runtime.resume(&call, b"many").unwrap();
        let call = amount_call(&mut runtime, AgentId(1));
        runtime.resume(&call, b"1").unwrap();
        runtime.run().unwrap();

        assert_eq!(count(&runtime, AgentId(1)), Some("1"));
        assert_eq!(
            count(&open(&path, &[COUNTER]), AgentId(1)),
            Some("1"),
            "the journal agrees"
        );
    }

    #[test]
    fn replay_gets_the_same_time_and_random_bytes() {
        // Calls out with 8 random bytes and the time, then waits.
        let wasm = wat::parse_str(
            r#"(module
                (import "rt" "random" (func $random (param i32 i32)))
                (import "rt" "now" (func $now (result i64)))
                (import "rt" "call" (func $call (param i32 i32)))
                (memory (export "memory") 1)
                (func (export "agent_buffer") (param i32) (result i32) (i32.const 64))
                (func (export "agent_step") (result i32)
                    (if (i32.load8_u (i32.const 64)) (then (return (i32.const 1))))
                    (call $random (i32.const 0) (i32.const 8))
                    (i64.store (i32.const 8) (call $now))
                    (call $call (i32.const 0) (i32.const 16))
                    (i32.const 0)))"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = open(&path, &[&wasm]);
        runtime.send(AgentId(1), b"go").unwrap();
        let calls = runtime.run().unwrap();

        let (random, time) = calls[0].request.split_at(8);
        let time = i64::from_le_bytes(time.try_into().unwrap());
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let now = i64::try_from(now.as_nanos()).unwrap();
        assert_ne!(random, [0; 8]);
        assert!((0..1_000_000_000).contains(&(now - time)));

        let mut runtime = open(&path, &[&wasm]);
        assert_eq!(runtime.run().unwrap(), calls);
        runtime.resume(&calls[0], b"").unwrap();
        assert!(runtime.run().unwrap().is_empty());
    }

    #[test]
    fn endless_loop_runs_out_of_fuel_and_fails() {
        let wasm = wat::parse_str(
            r#"(module
                (memory (export "memory") 1)
                (func (export "agent_buffer") (param i32) (result i32) (i32.const 0))
                (func (export "agent_step") (result i32)
                    (loop $forever (br $forever))
                    (i32.const 1)))"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = open(&dir.path().join("journal"), &[&wasm]);
        runtime.send(AgentId(1), b"go").unwrap();
        runtime.send(AgentId(1), b"go").unwrap();

        assert!(runtime.run().unwrap().is_empty());
        assert!(runtime.state(AgentId(1)).unwrap().is_empty());
    }

    #[test]
    fn message_arrives_once_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let relay = relay();
        let agents: &[&[u8]] = &[&relay, COUNTER];
        let mut runtime = open(&path, agents);
        let increment = forward(runtime.grant(AgentId(1), AgentId(2)).unwrap(), b"increment");
        runtime.send(AgentId(1), &increment).unwrap();
        runtime.send(AgentId(1), &increment).unwrap();

        let mut calls = vec![amount_call(&mut runtime, AgentId(2))];
        while !calls.is_empty() {
            // Crash while the counter waits with a message still queued.
            runtime = open(&path, agents);
            assert_eq!(runtime.run().unwrap(), calls);
            runtime.resume(&calls[0], b"1").unwrap();
            calls = runtime.run().unwrap();
        }
        assert_eq!(count(&open(&path, agents), AgentId(2)), Some("2"));
    }

    #[test]
    fn killing_the_leader_mid_invocation_loses_nothing() {
        let mut cluster = Cluster::new();
        cluster.node(1).campaign().unwrap();
        cluster.settle(all);
        cluster.node(1).send(AgentId(1), b"increment").unwrap();
        assert!(
            cluster.node(1).run().unwrap().is_empty(),
            "the call waits until its step is committed"
        );

        // Only node 2 gets the step, which commits it. Node 1 releases the call, then dies before
        // telling anyone the step committed.
        cluster.round(|from, to| (from, to) == (1, 2));
        cluster.round(|from, to| (from, to) == (2, 1));
        let calls = cluster.node(1).run().unwrap();
        assert_eq!(calls.len(), 1);
        cluster.nodes.remove(&1);

        // Node 3 lacks the step, so it cannot win. Node 2 wins and releases the same call.
        cluster.node(3).campaign().unwrap();
        cluster.settle(all);
        assert!(!cluster.node(3).is_serving());
        cluster.node(2).campaign().unwrap();
        cluster.settle(all);
        assert_eq!(cluster.node(2).run().unwrap(), calls);

        cluster.start(1);
        cluster.node(2).tick().unwrap();
        cluster.node(2).resume(&calls[0], b"1").unwrap();
        cluster.node(2).run().unwrap();
        cluster.settle(all);
        for id in 1..=3 {
            assert_eq!(count(cluster.node(id), AgentId(1)), Some("1"), "node {id}");
        }
    }

    #[test]
    fn a_deposed_leader_forgets_what_it_ran_alone() {
        let mut cluster = Cluster::new();
        cluster.node(1).campaign().unwrap();
        cluster.settle(all);

        // Node 1 runs an increment while partitioned; node 2 takes over and runs its own.
        let apart = |from, to| from != 1 && to != 1;
        cluster.node(1).send(AgentId(1), b"increment").unwrap();
        cluster.node(1).run().unwrap();
        cluster.node(2).campaign().unwrap();
        cluster.settle(apart);
        cluster.node(2).send(AgentId(1), b"increment").unwrap();
        cluster.node(2).run().unwrap();
        cluster.settle(apart);
        let calls = cluster.node(2).run().unwrap();
        cluster.node(2).resume(&calls[0], b"1").unwrap();
        cluster.node(2).run().unwrap();

        // The partition heals: node 1 must drop its increment, even after leading again.
        cluster.node(2).tick().unwrap();
        cluster.settle(all);
        cluster.node(1).campaign().unwrap();
        cluster.settle(all);
        assert!(cluster.node(1).run().unwrap().is_empty());
        cluster.settle(all);
        assert!(cluster.node(1).run().unwrap().is_empty());
        for id in 1..=3 {
            assert_eq!(count(cluster.node(id), AgentId(1)), Some("1"), "node {id}");
        }
    }

    #[test]
    fn a_run_takes_each_agent_once() {
        // Without this, an agent that messages itself would never let a run end.
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = open(&dir.path().join("journal"), &[&relay()]);
        let to_self = runtime.grant(AgentId(1), AgentId(1)).unwrap();
        runtime
            .send(AgentId(1), &forward(to_self, b"ping"))
            .unwrap();
        for _ in 0..3 {
            assert!(runtime.run().unwrap().is_empty());
            assert!(!runtime.is_idle());
        }
    }

    #[test]
    fn an_agent_reaches_only_agents_it_holds_a_capability_for() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let relay = relay();
        let agents: &[&[u8]] = &[&relay, COUNTER, COUNTER];
        let mut runtime = open(&path, agents);
        let granted = runtime.grant(AgentId(1), AgentId(2)).unwrap();
        runtime
            .send(AgentId(1), &forward(granted, b"increment"))
            .unwrap();
        // Agent 3's id, used as if it were a handle.
        runtime
            .send(AgentId(1), &forward(Handle(3), b"increment"))
            .unwrap();

        let calls = runtime.run().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].agent, AgentId(2));
        assert_eq!(
            open(&path, agents).run().unwrap(),
            calls,
            "the journal holds no message for agent 3"
        );
    }
}
