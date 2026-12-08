//! A prototype of the Colossal runtime.
//!
//! A [`Runtime`] hosts many agents. Each agent runs a Wasm module that handles one event at a
//! time: the steps from an event to its end are an invocation, and events that arrive meanwhile
//! wait in a queue. During an invocation the agent may wait on an external call. The runtime hands
//! the call to its caller, for example to a [`Gateway`], and feeds the result back in. An agent can
//! also send messages to other agents, which arrive as events.
//!
//! Every queued event and every step goes into one journal file, the only source of truth. The
//! runtime works in batches: [`Runtime::run`] steps every agent that has new input, writes the
//! batch to the journal, and only then releases the calls those steps made. A batch reaches the
//! disk whole or not at all, and a message is journaled in the same batch as the step that sent
//! it, so it is delivered exactly once. A restart reads the journal back. An agent's state is the
//! writes of its finished invocations, and its live instance is only a cache: it is evicted while
//! the agent waits, and rebuilt by replay when the result arrives.

mod agent;
mod gateway;
mod journal;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::mem;
use std::path::Path;

use wasmtime::{Result, bail, format_err};

use agent::Agent;
use journal::{Journal, Record};

pub use agent::Template;
pub use gateway::Gateway;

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

/// Many agents and their shared journal.
pub struct Runtime {
    journal: Journal,
    agents: HashMap<u64, Agent>,
    /// Records of agents not added yet: read back from the journal, or events sent since.
    parked: HashMap<u64, Vec<Record>>,
    /// Agents that may have input to run.
    ready: BTreeSet<u64>,
    /// Calls to release at the end of the next run.
    calls: Vec<Call>,
    /// Set while a run is in progress, and left set if it fails.
    running: bool,
}

impl Runtime {
    /// Opens the runtime's journal at `path`, creating it if missing. The agents it records come
    /// back as they are added again.
    pub fn open(path: &Path) -> Result<Self> {
        let (journal, records) = Journal::open(path)?;
        let mut parked: HashMap<u64, Vec<Record>> = HashMap::new();
        for (id, record) in records {
            parked.entry(id).or_default().push(record);
        }
        Ok(Self {
            journal,
            agents: HashMap::new(),
            parked,
            ready: BTreeSet::new(),
            calls: Vec::new(),
            running: false,
        })
    }

    /// Adds agent `id`, which runs `template` and starts with empty state.
    ///
    /// An agent the journal knows is restored, and must be added with the same template. If it
    /// was waiting on a call, the next run releases the call again: the caller cannot know
    /// whether it was made before the restart.
    pub fn add(&mut self, id: u64, template: &Template) -> Result<()> {
        if self.agents.contains_key(&id) {
            bail!("agent {id} already exists");
        }
        let records = self.parked.remove(&id).unwrap_or_default();
        let agent = Agent::new(id, template.clone(), records);
        if let Some(call) = agent.pending_call() {
            self.calls.push(call);
        }
        self.agents.insert(id, agent);
        // Events sent before the agent was added start at the next run.
        self.ready.insert(id);
        Ok(())
    }

    /// Queues `event` for agent `id`, which may be added later. It is on disk once the next run
    /// returns.
    pub fn send(&mut self, id: u64, event: &[u8]) {
        self.journal.append_event(id, event);
        self.queue(id, event.to_vec());
    }

    /// Delivers `result`, the answer to `call`. An answer to a call the agent no longer waits on,
    /// such as a late duplicate, is refused.
    pub fn resume(&mut self, call: &Call, result: &[u8]) -> Result<()> {
        let agent = self
            .agents
            .get_mut(&call.agent)
            .ok_or_else(|| format_err!("no agent {}", call.agent))?;
        agent.deliver(call.id, result)?;
        self.ready.insert(call.agent);
        Ok(())
    }

    /// Runs the agents that have input, writes the batch to the journal, and only then returns
    /// the calls the agents made.
    ///
    /// A run takes each agent once. Input an agent gets after its turn, such as a message it
    /// sends itself, waits for the next run: see [`Runtime::is_idle`]. Agents are evicted while
    /// they wait, since for now we assume a call outlasts a replay. An error stops the runtime,
    /// because memory may be ahead of the journal; reopen it to go on.
    pub fn run(&mut self) -> Result<Vec<Call>> {
        if self.running {
            bail!("the runtime stopped after an error; reopen it");
        }
        self.running = true;
        let mut ran = BTreeSet::new();
        let mut later = BTreeSet::new();
        let mut messages = Vec::new();
        while let Some(id) = self.ready.pop_first() {
            if !ran.insert(id) {
                later.insert(id);
                continue;
            }
            let agent = self
                .agents
                .get_mut(&id)
                .expect("only added agents get input");
            if let Some(call) = agent.advance(&mut self.journal, &mut messages)? {
                self.calls.push(call);
                agent.evict();
            }
            for (to, message) in messages.drain(..) {
                self.journal.append_event(to, &message);
                self.queue(to, message);
            }
        }
        self.ready = later;
        self.journal.sync()?;
        self.running = false;
        Ok(mem::take(&mut self.calls))
    }

    /// Whether the next run has nothing to do, unless new input arrives first.
    pub fn is_idle(&self) -> bool {
        self.ready.is_empty()
    }

    /// The committed state of agent `id`.
    pub fn state(&self, id: u64) -> Option<&State> {
        self.agents.get(&id).map(Agent::state)
    }

    /// Queues `event` for agent `id`, or keeps it until the agent is added.
    fn queue(&mut self, id: u64, event: Vec<u8>) {
        match self.agents.get_mut(&id) {
            Some(agent) => {
                agent.queue(event);
                self.ready.insert(id);
            }
            None => self
                .parked
                .entry(id)
                .or_default()
                .push(Record::Event(event)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));

    /// Opens the runtime at `path` with agents 1, 2 and so on, running `agents` in order.
    fn open(path: &Path, agents: &[&[u8]]) -> Runtime {
        let mut runtime = Runtime::open(path).unwrap();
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
        runtime.send(1, b"increment");
        runtime.send(1, b"increment");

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
        runtime.send(1, b"increment");
        runtime.send(1, b"increment");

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
        runtime.send(1, &event);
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
        runtime.send(1, b"increment");
        runtime.send(1, b"increment");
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
        runtime.send(1, b"go");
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
        runtime.send(1, b"go");
        runtime.send(1, b"go");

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
        runtime.send(1, b"increment");
        runtime.send(1, b"increment");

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
    fn a_run_takes_each_agent_once() {
        // An agent that messages itself would otherwise keep a run going forever.
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = open(&dir.path().join("journal"), &[&relay(1)]);
        runtime.send(1, b"ping");
        for _ in 0..3 {
            assert!(runtime.run().unwrap().is_empty());
            assert!(!runtime.is_idle());
        }
    }
}
