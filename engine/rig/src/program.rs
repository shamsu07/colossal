//! Programs in the host of `crates/worker`, as a worker runs them, but in this process: here their
//! state is in memory, and they can stay between two steps.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::sync::Arc;
use std::{mem, thread};

use colossal_core::{Seed, Time};
use colossal_loader::Code;
use colossal_worker::{Machine, Outside, THREAD_STACK, compile};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::SeedableRng;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::Result;

/// The most that a step may have on top of its program's start.
const MAX_MEMORY: usize = 256 << 20;

/// The engine, compiled once for all programs.
pub(crate) struct Engine {
    machine: Machine<Host>,
    blank: Start,
}

/// A program that has been loaded and waits for its first event. Any number can run from it.
#[derive(Clone)]
pub(crate) struct Start(Arc<File>);

pub(crate) struct Program(colossal_worker::Program<Host>);

/// An agent's named state, as it was when the turn began.
#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    pub(crate) values: BTreeMap<String, String>,
    pub(crate) lists: BTreeMap<String, Vec<String>>,
}

/// What a program reads and logs.
struct Host {
    state: State,
    log: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Read {
    Value(String),
    List {
        name: String,
        from: usize,
        to: usize,
    },
    Length(String),
}

/// What a step came to, as the adapter wrote it, and what the program logged meanwhile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Output {
    pub(crate) outcome: String,
    pub(crate) log: Vec<String>,
}

/// A step's input: when and with which seed it runs, and the event as the adapter reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Input {
    pub(crate) time: i64,
    pub(crate) seed: u64,
    pub(crate) event: String,
}

impl Engine {
    pub(crate) fn new(wasm: &[u8]) -> Result<Self> {
        let compiled = compile(wasm)?;
        let mut code = tempfile::NamedTempFile::new()?;
        code.write_all(&compiled.code)?;
        let code = Code::open(code.path(), Sha256::digest(&compiled.code).into())?;
        Ok(Self {
            machine: Machine::new(code)?,
            blank: Start::new(&compiled.blank)?,
        })
    }

    /// Runs the scripts in a new memory, and keeps it as they leave it.
    pub(crate) fn save(&self, scripts: &[&str]) -> Result<Vec<u8>> {
        let Program(mut program) = self.run(&self.blank, State::default())?;
        let scripts: Vec<_> = scripts.iter().map(ToString::to_string).collect();
        // Without the engine's own functions that were running.
        program
            .load(&scripts)
            .map_err(|error| error.root_cause().to_string())?;
        Ok(program.memory().to_vec())
    }

    pub(crate) fn run(&self, start: &Start, state: State) -> Result<Program> {
        let log = Vec::new();
        let host = Host { state, log };
        let start = colossal_loader::Start::open(start.0.as_fd())?;
        let program = self.machine.start(start, MAX_MEMORY, host)?;
        Ok(Program(program))
    }
}

impl Start {
    pub(crate) fn new(saved: &[u8]) -> io::Result<Self> {
        let mut file = tempfile::tempfile()?;
        file.write_all(saved)?;
        Ok(Self(Arc::new(file)))
    }
}

impl Program {
    /// Hands in one event.
    pub(crate) fn step(&mut self, input: &Input) -> Result<Output> {
        let input = colossal_worker::Input {
            time: Time(input.time.try_into()?),
            seed: Seed(ChaCha20Rng::seed_from_u64(input.seed).get_seed()),
            events: vec![input.event.clone()],
        };
        let outcomes = self.0.step(&input);
        let mut outcomes = outcomes.map_err(|error| error.root_cause().to_string())?;
        Ok(Output {
            outcome: outcomes.pop().ok_or("the step came to nothing")?,
            log: mem::take(&mut self.0.outside().log),
        })
    }

    pub(crate) fn memory(&self) -> &[u8] {
        self.0.memory()
    }
}

impl Outside for Host {
    fn read(&mut self, what: &str) -> io::Result<Option<String>> {
        Ok(match serde_json::from_str(what)? {
            Read::Value(name) => self.state.values.get(&name).cloned(),
            Read::List { name, from, to } => self
                .state
                .lists
                .get(&name)
                .and_then(|items| items.get(from..to))
                .map(|items| format!("[{}]", items.join(","))),
            Read::Length(name) => self
                .state
                .lists
                .get(&name)
                .map(|items| items.len().to_string()),
        })
    }

    fn log(&mut self, line: &str) -> io::Result<()> {
        self.log.push(line.to_owned());
        Ok(())
    }
}

/// A thread that programs can run on.
pub(crate) fn thread() -> thread::Builder {
    thread::Builder::new().stack_size(THREAD_STACK)
}
