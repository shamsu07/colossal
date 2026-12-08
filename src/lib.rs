//! A prototype of the Colossal runtime.
//!
//! A [`Runtime`] is one node of a group that hosts many agents. Each agent runs a Wasm module that
//! handles one event at a time: the steps from an event to its end are an invocation, and events
//! that arrive meanwhile wait in a queue. During an invocation the agent may wait on an external
//! call. The runtime hands the call to its caller, for example to a [`Gateway`], and feeds the
//! result back in. An agent can also send messages to other agents, which arrive as events.
//!
//! Every queued event and every step goes into one journal, the only source of truth, which Raft
//! keeps the same on every node. One node leads. It works in batches: [`Runtime::run`] steps every
//! agent that has new input and proposes the batch as one log entry. The calls those steps made are
//! released only once the entry is committed, which means a majority of the nodes have it on disk.
//! An entry commits whole or not at all, and a message is in the same entry as the step that sent
//! it, so it is delivered exactly once.
//!
//! Every node applies committed entries to its own copy of the agents, without running them, so
//! any up-to-date node can take over. A new leader releases again every call its agents wait on,
//! under the same ids. An agent's live instance is only a cache: it is evicted while the agent
//! waits, and rebuilt by replay when the result arrives.
//!
//! The caller is the controller: it tells a node when to campaign, ticks the leader's clock, and
//! carries the messages nodes send each other. Raft itself is TiKV's raft-rs.

mod agent;
mod gateway;
mod journal;
mod replica;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::mem;
use std::path::Path;

use wasmtime::{Result, bail, format_err};

use agent::Agent;
use journal::{Batch, Record};
use replica::Replica;

pub use agent::Template;
pub use gateway::Gateway;
pub use raft::eraftpb::Message;

/// An agent's durable key-value state.
pub type State = BTreeMap<String, String>;

/// An external call an agent waits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// The agent that made the call.
    pub agent: u64,
    /// Unique to this call, and the same whenever it is released again, such as after a restart.
    /// A server can use it to run a repeated call only once.
    pub id: u128,
    /// What the agent asked for.
    pub request: Vec<u8>,
}

/// One node: its copy of the journal, and the agents applied from it.
pub struct Runtime {
    replica: Replica,
    agents: HashMap<u64, Agent>,
    /// Records of agents not added yet.
    parked: HashMap<u64, Vec<Record>>,
    /// How many log entries the agents reflect. On the serving leader, these include entries it
    /// proposed that are not committed yet.
    applied: u64,
    /// Whether this node serves as the leader: it takes input, runs agents and releases calls.
    serving: bool,
    /// Records for the leader's next entry.
    batch: Batch,
    /// Agents that may have input to run.
    ready: BTreeSet<u64>,
    /// Calls made in entries not committed yet, each with the index of its entry.
    waiting: Vec<(u64, Call)>,
    /// Committed calls, to release at the next run.
    released: Vec<Call>,
    /// Set while a change may write the journal, and left set if it fails.
    stopped: bool,
}

impl Runtime {
    /// Opens node `node` of the group `members`, with its journal at `path`, creating it if
    /// missing. The agents it records come back as they are added again and the node learns what
    /// is committed.
    pub fn open(path: &Path, node: u64, members: &[u64]) -> Result<Self> {
        Ok(Self {
            replica: Replica::open(node, members, path)?,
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

    /// Adds agent `id`, which runs `template` and starts with empty state. Every node must add the
    /// same agents with the same templates.
    ///
    /// If the agent waits on a call and this node serves, the next run releases the call again:
    /// the caller cannot know whether it was made.
    pub fn add(&mut self, id: u64, template: &Template) -> Result<()> {
        if self.agents.contains_key(&id) {
            bail!("agent {id} already exists");
        }
        let records = self.parked.remove(&id).unwrap_or_default();
        let agent = Agent::new(id, template.clone(), records);
        if self.serving {
            self.released.extend(agent.pending_call());
            // Events sent before the agent was added start at the next run.
            self.ready.insert(id);
        }
        self.agents.insert(id, agent);
        Ok(())
    }

    /// Makes this node campaign to lead. It serves once it wins and has committed an entry of its
    /// own term.
    pub fn campaign(&mut self) -> Result<()> {
        self.change(|node| {
            node.replica.campaign()?;
            node.catch_up()
        })
    }

    /// Advances the clock of this node, if it leads, by one tick: it sends a heartbeat, which also
    /// brings back followers that missed messages. Call it regularly.
    pub fn tick(&mut self) -> Result<()> {
        self.change(|node| {
            node.replica.tick();
            node.catch_up()
        })
    }

    /// Handles a message from another node.
    pub fn receive(&mut self, message: Message) -> Result<()> {
        self.change(|node| {
            node.replica.receive(message)?;
            node.catch_up()
        })
    }

    /// Takes the messages this node sends, for the caller to deliver. Each names its receiver.
    pub fn outbox(&mut self) -> Vec<Message> {
        self.replica.outbox()
    }

    /// Whether this node serves as the leader. Only the serving leader takes input and runs agents.
    pub fn is_serving(&self) -> bool {
        self.serving
    }

    /// Queues `event` for agent `id`, which may be added later. The event goes into the entry of
    /// the next run.
    pub fn send(&mut self, id: u64, event: &[u8]) -> Result<()> {
        self.check_serving()?;
        self.queue(id, event.to_vec());
        Ok(())
    }

    /// Delivers `result`, the answer to `call`. An answer to a call the agent no longer waits on,
    /// such as a late duplicate, is refused.
    pub fn resume(&mut self, call: &Call, result: &[u8]) -> Result<()> {
        self.check_serving()?;
        let agent = self
            .agents
            .get_mut(&call.agent)
            .ok_or_else(|| format_err!("no agent {}", call.agent))?;
        agent.deliver(call.id, result)?;
        self.ready.insert(call.agent);
        Ok(())
    }

    /// Runs the agents that have input and proposes what they did as one log entry. Returns the
    /// calls that are committed and not released yet: on a lone node, those of this run.
    ///
    /// A run takes each agent once. Input an agent gets after its turn, such as a message it
    /// sends itself, waits for the next run: see [`Runtime::is_idle`]. Agents are evicted while
    /// they wait, since for now we assume a call outlasts a replay.
    pub fn run(&mut self) -> Result<Vec<Call>> {
        self.change(Self::run_agents)
    }

    /// Whether the next run has nothing to do, unless new input arrives first.
    pub fn is_idle(&self) -> bool {
        self.ready.is_empty()
    }

    /// The state of agent `id`, as of the entries this node has applied. On the serving leader,
    /// these include entries not committed yet.
    pub fn state(&self, id: u64) -> Option<&State> {
        self.agents.get(&id).map(Agent::state)
    }

    /// Makes a change that may write the journal. If it fails, the node stops for good, since
    /// memory may be ahead of the journal or the journal may not match its files. Reopen it to go
    /// on.
    fn change<T>(&mut self, change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.stopped {
            bail!("the node stopped after an error; reopen it");
        }
        self.stopped = true;
        let value = change(self)?;
        self.stopped = false;
        Ok(value)
    }

    fn check_serving(&self) -> Result<()> {
        if !self.serving {
            bail!("this node is not the serving leader");
        }
        Ok(())
    }

    fn run_agents(&mut self) -> Result<Vec<Call>> {
        self.check_serving()?;
        let mut ran = BTreeSet::new();
        let mut later = BTreeSet::new();
        let mut messages = Vec::new();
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
            if let Some(call) = agent.advance(&mut self.batch, &mut messages)? {
                calls.push(call);
                agent.evict();
            }
            for (to, message) in messages.drain(..) {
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

    /// Brings the agents up to the commit index, and releases the calls that are now committed.
    ///
    /// A leader that lost the lead first forgets what it ran ahead of the log. A leader that
    /// starts serving releases every call its agents wait on, since the old leader may have
    /// released them or not.
    fn catch_up(&mut self) -> Result<()> {
        let mut committed = self.replica.advance()?;
        if self.serving && !self.replica.serving() {
            self.reset();
            committed = self.replica.committed()?;
        }
        for entry in committed {
            // The serving leader applied its own entries when it ran them.
            if entry.index <= self.applied {
                continue;
            }
            for (id, record) in journal::records(&entry.data)? {
                self.apply(id, record);
            }
            self.applied = entry.index;
        }
        if !self.serving && self.replica.serving() {
            self.serving = true;
            self.released
                .extend(self.agents.values().filter_map(Agent::pending_call));
            self.ready.extend(self.agents.keys());
        }
        let commit = self.replica.commit();
        let committed = self.waiting.extract_if(.., |(index, _)| *index <= commit);
        self.released.extend(committed.map(|(_, call)| call));
        Ok(())
    }

    /// Forgets everything applied, to apply the committed log again.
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

    /// Queues `event` for agent `id` in the leader's next entry.
    fn queue(&mut self, id: u64, event: Vec<u8>) {
        self.batch.append_event(id, &event);
        if self.agents.contains_key(&id) {
            self.ready.insert(id);
        }
        self.apply(id, Record::Event(event));
    }

    /// Applies a record to agent `id`, or keeps it until the agent is added.
    fn apply(&mut self, id: u64, record: Record) {
        match self.agents.get_mut(&id) {
            Some(agent) => agent.apply(record),
            None => self.parked.entry(id).or_default().push(record),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));

    /// Opens a lone node at `path`, makes it lead, and adds agents 1, 2 and so on, running
    /// `agents` in order.
    fn open(path: &Path, agents: &[&[u8]]) -> Runtime {
        let mut runtime = Runtime::open(path, 1, &[1]).unwrap();
        runtime.campaign().unwrap();
        for (id, wasm) in (1..).zip(agents) {
            runtime.add(id, &Template::new(wasm).unwrap()).unwrap();
        }
        runtime
    }

    fn count(runtime: &Runtime, id: u64) -> Option<&str> {
        runtime.state(id)?.get("count").map(String::as_str)
    }

    /// Runs `runtime` and returns the one call it releases, which must be agent `id` asking for an
    /// amount.
    fn amount_call(runtime: &mut Runtime, id: u64) -> Call {
        let mut calls = runtime.run().unwrap();
        assert_eq!(calls.len(), 1);
        let call = calls.remove(0);
        assert_eq!((call.agent, call.request.as_slice()), (id, &b"amount"[..]));
        call
    }

    /// Nodes 1, 2 and 3, each with the counter as agent 1, and the network between them, which
    /// carries messages only when the test says so.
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
            node.add(1, &self.template).unwrap();
            self.nodes.insert(id, node);
        }

        fn node(&mut self, id: u64) -> &mut Runtime {
            self.nodes.get_mut(&id).unwrap()
        }

        /// Sends the messages in every node's outbox, delivering those `link` lets through and
        /// losing the rest. Returns whether there were any.
        fn round(&mut self, link: impl Fn(u64, u64) -> bool) -> bool {
            let sent: Vec<Message> = self.nodes.values_mut().flat_map(Runtime::outbox).collect();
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

        /// Sends messages, and the answers to them, until no more come.
        fn settle(&mut self, link: impl Fn(u64, u64) -> bool) {
            while self.round(&link) {}
        }
    }

    /// Every link works.
    fn all(_: u64, _: u64) -> bool {
        true
    }

    /// An agent that forwards every event to agent `to`.
    fn relay(to: u64) -> Vec<u8> {
        wat::parse_str(format!(
            r#"(module
                (import "rt" "send" (func $send (param i64 i32 i32)))
                (memory (export "memory") 1)
                (global $len (mut i32) (i32.const 0))
                (func (export "agent_buffer") (param $len i32) (result i32)
                    (global.set $len (local.get $len))
                    (i32.const 0))
                (func (export "agent_step") (result i32)
                    ;; The event starts after its tag byte.
                    (call $send (i64.const {to}) (i32.const 1)
                        (i32.sub (global.get $len) (i32.const 1)))
                    (i32.const 1)))"#
        ))
        .unwrap()
    }

    #[test]
    fn increments_queue_behind_the_open_invocation() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = open(&dir.path().join("journal"), &[COUNTER]);
        runtime.send(1, b"increment").unwrap();
        runtime.send(1, b"increment").unwrap();

        // The first increment waits on its call, and the second waits for the first.
        let first = amount_call(&mut runtime, 1);
        runtime.resume(&first, b"1").unwrap();
        let second = amount_call(&mut runtime, 1);
        assert_ne!(first.id, second.id);
        assert!(
            runtime.resume(&first, b"1").is_err(),
            "a late duplicate answer is refused"
        );
        runtime.resume(&second, b"1").unwrap();
        assert!(runtime.run().unwrap().is_empty());

        assert_eq!(count(&runtime, 1), Some("2"));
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
        runtime.send(1, b"increment").unwrap();
        runtime.send(1, b"increment").unwrap();

        let mut calls = runtime.run().unwrap();
        while !calls.is_empty() {
            // The process dies before the call is answered. The restart releases it again.
            runtime = open(&path, &[COUNTER]);
            assert_eq!(runtime.run().unwrap(), calls);
            runtime.resume(&calls[0], b"1").unwrap();
            calls = runtime.run().unwrap();
        }
        assert_eq!(count(&open(&path, &[COUNTER]), 1), Some("2"));
    }

    #[test]
    fn a_step_journals_its_event_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = open(&path, &[COUNTER]);
        let event = vec![b'x'; 10_000];
        runtime.send(1, &event).unwrap();
        amount_call(&mut runtime, 1);

        // The design's budget (G2.1): a step's journal bytes are at most its input and outputs,
        // plus 256 bytes.
        let bytes = std::fs::metadata(&path).unwrap().len() as usize;
        assert!(
            bytes <= event.len() + b"amount".len() + 256,
            "{bytes} bytes"
        );
    }

    #[test]
    fn trap_fails_the_invocation_and_the_next_one_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = open(&path, &[COUNTER]);
        runtime.send(1, b"increment").unwrap();
        runtime.send(1, b"increment").unwrap();
        let call = amount_call(&mut runtime, 1);

        // The amount is not a number, so the agent traps, and the next increment starts.
        runtime.resume(&call, b"many").unwrap();
        let call = amount_call(&mut runtime, 1);
        runtime.resume(&call, b"1").unwrap();
        runtime.run().unwrap();

        assert_eq!(count(&runtime, 1), Some("1"));
        assert_eq!(
            count(&open(&path, &[COUNTER]), 1),
            Some("1"),
            "the journal agrees"
        );
    }

    #[test]
    fn replay_gets_the_same_time_and_random_bytes() {
        // On an event, the agent calls out with 8 random bytes and the time, then waits.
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
        runtime.send(1, b"go").unwrap();
        let calls = runtime.run().unwrap();

        let (random, time) = calls[0].request.split_at(8);
        let time = i64::from_le_bytes(time.try_into().unwrap());
        let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        assert_ne!(random, [0; 8]);
        assert!((0..1_000_000_000).contains(&(elapsed.as_nanos() as i64 - time)));

        // After a restart, the result arrives and replay must make the same call again.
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
        runtime.send(1, b"go").unwrap();
        runtime.send(1, b"go").unwrap();

        // Both invocations fail, and the runtime carries on.
        assert!(runtime.run().unwrap().is_empty());
        assert!(runtime.state(1).unwrap().is_empty());
    }

    #[test]
    fn message_arrives_once_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let relay = relay(2);
        let agents: &[&[u8]] = &[&relay, COUNTER];
        let mut runtime = open(&path, agents);
        runtime.send(1, b"increment").unwrap();
        runtime.send(1, b"increment").unwrap();

        // The relay forwards both increments. The counter starts the first and queues the second.
        let mut calls = vec![amount_call(&mut runtime, 2)];
        while !calls.is_empty() {
            // The process dies while the counter waits, with a message still queued.
            runtime = open(&path, agents);
            assert_eq!(runtime.run().unwrap(), calls);
            runtime.resume(&calls[0], b"1").unwrap();
            calls = runtime.run().unwrap();
        }
        assert_eq!(count(&open(&path, agents), 2), Some("2"));
    }

    #[test]
    fn killing_the_leader_mid_invocation_loses_nothing() {
        let mut cluster = Cluster::new();
        cluster.node(1).campaign().unwrap();
        cluster.settle(all);
        cluster.node(1).send(1, b"increment").unwrap();
        assert!(
            cluster.node(1).run().unwrap().is_empty(),
            "the call waits until its step is committed"
        );

        // Node 2 stores the step and says so, which commits it, and node 1 releases the call. Node
        // 1 dies before it tells anyone the step is committed, and node 3 never got the step.
        cluster.round(|from, to| (from, to) == (1, 2));
        cluster.round(|from, to| (from, to) == (2, 1));
        let calls = cluster.node(1).run().unwrap();
        assert_eq!(calls.len(), 1);
        cluster.nodes.remove(&1);

        // Node 3 lacks the step, so it can't win the lead. Node 2 can, and it releases the same
        // call again rather than making a new one.
        cluster.node(3).campaign().unwrap();
        cluster.settle(all);
        assert!(!cluster.node(3).is_serving());
        cluster.node(2).campaign().unwrap();
        cluster.settle(all);
        assert_eq!(cluster.node(2).run().unwrap(), calls);

        // Node 1 comes back while the invocation finishes, and node 2's heartbeat finds it. Every
        // node agrees on the count.
        cluster.start(1);
        cluster.node(2).tick().unwrap();
        cluster.node(2).resume(&calls[0], b"1").unwrap();
        cluster.node(2).run().unwrap();
        cluster.settle(all);
        for id in 1..=3 {
            assert_eq!(count(cluster.node(id), 1), Some("1"), "node {id}");
        }
    }

    #[test]
    fn a_deposed_leader_forgets_what_it_ran_alone() {
        let mut cluster = Cluster::new();
        cluster.node(1).campaign().unwrap();
        cluster.settle(all);

        // Node 1 runs an increment, but the network has cut it off. Node 2 takes the lead and runs
        // an increment of its own.
        let apart = |from, to| from != 1 && to != 1;
        cluster.node(1).send(1, b"increment").unwrap();
        cluster.node(1).run().unwrap();
        cluster.node(2).campaign().unwrap();
        cluster.settle(apart);
        cluster.node(2).send(1, b"increment").unwrap();
        cluster.node(2).run().unwrap();
        cluster.settle(apart);
        let calls = cluster.node(2).run().unwrap();
        cluster.node(2).resume(&calls[0], b"1").unwrap();
        cluster.node(2).run().unwrap();

        // Node 1 hears the new leader's heartbeat and drops its own increment. When it leads again,
        // it has nothing left to run.
        cluster.node(2).tick().unwrap();
        cluster.settle(all);
        cluster.node(1).campaign().unwrap();
        cluster.settle(all);
        assert!(cluster.node(1).run().unwrap().is_empty());
        cluster.settle(all);
        assert!(cluster.node(1).run().unwrap().is_empty());
        for id in 1..=3 {
            assert_eq!(count(cluster.node(id), 1), Some("1"), "node {id}");
        }
    }

    #[test]
    fn a_run_takes_each_agent_once() {
        // An agent that messages itself would otherwise keep a run going forever.
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = open(&dir.path().join("journal"), &[&relay(1)]);
        runtime.send(1, b"ping").unwrap();
        for _ in 0..3 {
            assert!(runtime.run().unwrap().is_empty());
            assert!(!runtime.is_idle());
        }
    }
}
