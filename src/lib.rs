//! A prototype of the Colossal runtime.
//!
//! A [`Runtime`] hosts many agents. Each agent runs a Wasm module that handles one event at a
//! time: the steps from an event to its end are an invocation, and events that arrive meanwhile
//! wait in a queue. During an invocation the agent may wait on an external call. The runtime hands
//! the call to its caller and feeds the result back in.
//!
//! Every queued event and every step goes into one journal file, the only source of truth. The
//! runtime works in batches: [`Runtime::run`] steps every agent that has new input, syncs the
//! journal once, and only then releases the calls those steps made. A restart reads the journal
//! back. An agent's state is the writes of its finished invocations, and its live instance is only
//! a cache: it is evicted while the agent waits, and rebuilt by replay when the result arrives.

mod agent;
mod journal;

use std::collections::{BTreeMap, HashMap};
use std::mem;
use std::path::Path;

use wasmtime::{Result, bail, format_err};

use agent::Agent;
use journal::{Journal, Record};

pub use agent::Template;

/// An agent's durable key-value state.
pub type State = BTreeMap<String, String>;

/// Many agents and their shared journal.
pub struct Runtime {
    journal: Journal,
    /// Journaled records of agents not added since the journal was opened.
    recovered: HashMap<u64, Vec<Record>>,
    agents: HashMap<u64, Agent>,
    /// Agents given input since the last run.
    ready: Vec<u64>,
    /// Calls to release at the end of the next run, each with the agent that waits on it.
    calls: Vec<(u64, Vec<u8>)>,
    /// Set while a run is in progress, and left set if it fails.
    running: bool,
}

impl Runtime {
    /// Opens the runtime's journal at `path`, creating it if missing. The agents it records come
    /// back as they are added again.
    pub fn open(path: &Path) -> Result<Self> {
        let (journal, records) = Journal::open(path)?;
        let mut recovered: HashMap<u64, Vec<Record>> = HashMap::new();
        for (id, record) in records {
            recovered.entry(id).or_default().push(record);
        }
        Ok(Self {
            journal,
            recovered,
            agents: HashMap::new(),
            ready: Vec::new(),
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
        let records = self.recovered.remove(&id).unwrap_or_default();
        let agent = Agent::new(id, template.clone(), records);
        if let Some(call) = agent.pending_call() {
            self.calls.push((id, call.to_vec()));
        }
        self.agents.insert(id, agent);
        Ok(())
    }

    /// Queues `event` for agent `id`. It is on disk once the next run returns.
    pub fn send(&mut self, id: u64, event: &[u8]) -> Result<()> {
        let agent = self
            .agents
            .get_mut(&id)
            .ok_or_else(|| format_err!("no agent {id}"))?;
        agent.send(event, &mut self.journal);
        self.ready.push(id);
        Ok(())
    }

    /// Delivers `result`, the answer to the call agent `id` waits on.
    pub fn resume(&mut self, id: u64, result: &[u8]) -> Result<()> {
        let agent = self
            .agents
            .get_mut(&id)
            .ok_or_else(|| format_err!("no agent {id}"))?;
        agent.deliver(result)?;
        self.ready.push(id);
        Ok(())
    }

    /// Runs every agent given input since the last run, syncs the journal once, and only then
    /// returns the calls the agents made, each with the agent that waits on it.
    ///
    /// Agents are evicted while they wait: for now we assume a call outlasts a replay. An error
    /// stops the runtime, since memory may be ahead of the journal; reopen it to go on.
    pub fn run(&mut self) -> Result<Vec<(u64, Vec<u8>)>> {
        if self.running {
            bail!("the runtime stopped after an error; reopen it");
        }
        self.running = true;
        for id in mem::take(&mut self.ready) {
            let agent = self
                .agents
                .get_mut(&id)
                .expect("only added agents get input");
            if let Some(call) = agent.advance(&mut self.journal)? {
                self.calls.push((id, call.to_vec()));
                agent.evict();
            }
        }
        self.journal.sync()?;
        self.running = false;
        Ok(mem::take(&mut self.calls))
    }

    /// The committed state of agent `id`.
    pub fn state(&self, id: u64) -> Option<&State> {
        self.agents.get(&id).map(Agent::state)
    }
}

#[cfg(test)]
mod tests {
    use wasmtime::Engine;

    use super::*;

    const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));

    /// Opens the runtime at `path` with one counter, agent 1.
    fn open(path: &Path) -> Runtime {
        let template = Template::new(&Engine::default(), COUNTER).unwrap();
        let mut runtime = Runtime::open(path).unwrap();
        runtime.add(1, &template).unwrap();
        runtime
    }

    fn count(runtime: &Runtime) -> Option<&str> {
        runtime.state(1)?.get("count").map(String::as_str)
    }

    fn asks_for_amount() -> Vec<(u64, Vec<u8>)> {
        vec![(1, b"amount".to_vec())]
    }

    #[test]
    fn increments_queue_behind_the_open_invocation() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = open(&dir.path().join("journal"));
        runtime.send(1, b"increment").unwrap();
        runtime.send(1, b"increment").unwrap();

        // The first increment waits on its call, and the second waits for the first.
        assert_eq!(runtime.run().unwrap(), asks_for_amount());
        runtime.resume(1, b"1").unwrap();
        assert_eq!(runtime.run().unwrap(), asks_for_amount());
        runtime.resume(1, b"1").unwrap();
        assert!(runtime.run().unwrap().is_empty());

        assert_eq!(count(&runtime), Some("2"));
        assert!(
            runtime.resume(1, b"1").is_err(),
            "nothing waits for a result"
        );
    }

    #[test]
    fn restart_while_waiting_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = open(&path);
        runtime.send(1, b"increment").unwrap();
        runtime.send(1, b"increment").unwrap();

        let mut calls = runtime.run().unwrap();
        while !calls.is_empty() {
            // The process dies before the call is answered. The restart releases it again.
            runtime = open(&path);
            assert_eq!(runtime.run().unwrap(), calls);
            runtime.resume(1, b"1").unwrap();
            calls = runtime.run().unwrap();
        }
        assert_eq!(count(&open(&path)), Some("2"));
    }

    #[test]
    fn trap_fails_the_invocation_and_the_next_one_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = open(&path);
        runtime.send(1, b"increment").unwrap();
        runtime.send(1, b"increment").unwrap();
        runtime.run().unwrap();

        // The amount is not a number, so the agent traps.
        runtime.resume(1, b"many").unwrap();
        assert_eq!(runtime.run().unwrap(), asks_for_amount());
        runtime.resume(1, b"1").unwrap();
        runtime.run().unwrap();

        assert_eq!(count(&runtime), Some("1"));
        assert_eq!(count(&open(&path)), Some("1"), "the journal agrees");
    }
}
