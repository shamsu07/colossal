//! A machine with workers, on which the agents of a [`World`] run.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;
use std::{env, fs};

use colossal_core::{
    Agent, AgentChange, AgentRef, BoundaryId, Build, Command, Digest, Key, Limits, Micros, Name,
    Part, Record, Run, Seed, Step, Time,
};
use colossal_loader::Code;
use colossal_node::Ran;
use colossal_steps::testing::{HOME, World};
use colossal_steps::{Done, Fault, Steps, Workshop};
use colossal_worker::{Compiled, Input, Job, Probe, Setup, Start, Task, Turn, compile, digest};
use rustix::event::{Timespec, poll};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

/// What a program of these tests comes to that loaded nothing.
const NOTHING: &str = r#"{"status":"done","effects":[]}"#;

pub(crate) const ENGINE: &str = include_str!("engine.wat");
pub(crate) const ADAPTER: &str = "an adapter";

pub(crate) struct Site {
    pub(crate) world: World,
    pub(crate) steps: Steps,
    pub(crate) folder: TempDir,
    done: VecDeque<Done>,
}

fn hash(bytes: &[u8]) -> Digest {
    Digest(Sha256::digest(bytes).into())
}

fn start(memory: &[u8]) -> Start {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(memory).unwrap();
    Start::new(File::open(file.path()).unwrap(), hash(memory))
}

/// The program of a worker, which this one is too.
fn worker() -> PathBuf {
    env::current_exe().unwrap()
}

fn setup(program: PathBuf, compiled: &Compiled, blank: Start) -> Setup {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("engine");
    fs::write(&path, &compiled.code).unwrap();
    let next = Input {
        time: Time(1),
        seed: Seed([0; 32]),
        events: vec!["{}".to_owned()],
    };
    let past = Vec::new();
    Setup {
        program,
        code: Code::open(&path, hash(&compiled.code).0).unwrap(),
        processors: 2,
        workers: 20,
        probe: Probe {
            job: Job {
                boundary: BoundaryId(0),
                start: blank,
                limits: colossal_worker::Limits {
                    memory: 1 << 20,
                    time: Micros(1_000_000),
                },
                task: Task::Run(Turn { past, next }),
            },
            digest: digest(&[NOTHING.to_owned()]),
        },
    }
}

fn open(folder: &Path, worker: PathBuf, (engine, adapter): (&str, &str), most_bytes: u64) -> Steps {
    let engine = wat::parse_str(engine).unwrap();
    let compiled = compile(&engine).unwrap();
    let blank = start(&compiled.blank);
    let workshop = Workshop {
        engine: hash(&engine),
        blank: blank.clone(),
        adapter: adapter.to_owned(),
        folder: folder.to_owned(),
        most_bytes,
    };
    Steps::open(setup(worker, &compiled, blank), workshop).unwrap()
}

impl Site {
    pub(crate) fn new() -> Self {
        Self::with_room(u64::MAX)
    }

    pub(crate) fn with_room(most_bytes: u64) -> Self {
        let folder = tempfile::tempdir().unwrap();
        Self {
            world: World::new(1, Limits::NONE),
            steps: open(folder.path(), worker(), (ENGINE, ADAPTER), most_bytes),
            folder,
            done: VecDeque::new(),
        }
    }

    /// Another process, on the same disk.
    pub(crate) fn restart(&mut self) {
        self.upgrade(ENGINE, ADAPTER);
    }

    /// Another process, of another release.
    pub(crate) fn upgrade(&mut self, engine: &str, adapter: &str) {
        self.steps = open(self.folder.path(), worker(), (engine, adapter), u64::MAX);
    }

    /// Another process, which finds no starts and no program of a worker.
    pub(crate) fn restart_with_nothing(&mut self) {
        for file in self.files() {
            fs::remove_file(file).unwrap();
        }
        let nowhere = self.folder.path().join("worker");
        self.steps = open(self.folder.path(), nowhere, (ENGINE, ADAPTER), u64::MAX);
    }

    /// An engine that sets something else in a turn's first step.
    pub(crate) fn other_engine() -> String {
        let other = ENGINE.replace(r#"\"value\":2"#, r#"\"value\":3"#);
        assert_ne!(other, ENGINE);
        other
    }

    pub(crate) fn prepare(&mut self, text: &str) -> Result<Build, Fault> {
        let ticket = self
            .steps
            .prepare(&self.world.state, HOME, text.to_owned())
            .unwrap();
        loop {
            if let Some(prepared) = self.steps.take_prepared().pop() {
                assert_eq!(prepared.ticket, ticket);
                return prepared.build;
            }
            self.go_on();
        }
    }

    pub(crate) fn add(&mut self, text: &str) -> Name {
        let build = self.prepare(text).unwrap();
        self.world.add_program(build, text)
    }

    /// A new agent, and what it takes to run its first step.
    pub(crate) fn agent(&mut self, id: u32, program: &Name) -> (AgentRef, Run) {
        let agent = self.world.make_agent(&id.to_string(), program, "1");
        let run = self.world.next_run(agent).unwrap();
        (agent, run)
    }

    /// Lets the agent run this program from now on, and begins a turn with it.
    pub(crate) fn next_turn(&mut self, agent: AgentRef, program: &Name) -> Run {
        let change = AgentChange::Program(program.clone());
        let another = Command::Agent { agent, change };
        let head = &self.world.state[&Key::Agent(agent, Part::Head)];
        let message = Command::Message {
            boundary: HOME,
            name: Agent::try_from(head.clone()).unwrap().name,
            text: b"1".to_vec(),
            otherwise_make: None,
        };
        for command in [another, message] {
            self.world.command(command).unwrap();
        }
        self.world.next_run(agent).unwrap()
    }

    /// Runs a turn's first step, which is said to have taken this long, and waits for its timer.
    pub(crate) fn second_step(&mut self, first: &Run, took: Micros) -> Run {
        let mut done = self.run(first).ran;
        if let Ran::Step { ran, .. } = &mut done {
            *ran = took;
        }
        self.save(first, done);
        loop {
            if let Some(run) = self.world.next_run(first.next.agent) {
                return run;
            }
            assert!(self.world.wait(), "the turn waits for nothing");
        }
    }

    pub(crate) fn do_chores(&mut self) {
        while let Some(chore) = self.steps.take_chore() {
            self.steps.did(chore.run());
        }
    }

    /// Does what there is to do, or waits until there is something.
    pub(crate) fn go_on(&mut self) {
        self.do_chores();
        let left = self.steps.due().saturating_duration_since(Instant::now());
        let left = Timespec::try_from(left).unwrap();
        poll(&mut self.steps.poll_fds().collect::<Vec<_>>(), Some(&left)).unwrap();
        self.steps.pump(&self.world.state).unwrap();
    }

    pub(crate) fn wait(&mut self) -> Done {
        loop {
            let due = self.steps.due();
            let done = self.steps.take_done();
            // Whoever sleeps until it is due doesn't miss them.
            assert!(done.is_empty() || due <= Instant::now());
            self.done.extend(done);
            if let Some(done) = self.done.pop_front() {
                return done;
            }
            self.go_on();
        }
    }

    pub(crate) fn run(&mut self, run: &Run) -> Done {
        let ticket = self.steps.start(&self.world.state, run).unwrap();
        let done = self.wait();
        assert_eq!(Some(done.ticket), ticket);
        done
    }

    /// Saves the record of a step that ran.
    pub(crate) fn save(&mut self, run: &Run, ran: Ran) {
        let Ran::Step {
            events,
            ran,
            digest,
            result,
            ..
        } = ran
        else {
            panic!("{ran:?}");
        };
        let next = &run.next;
        let step = Step {
            agent: next.agent,
            turn: next.turn,
            step: next.step,
            given: next.given.clone(),
            events,
            ran,
            digest,
            result,
        };
        self.world.save(Record::Step(step)).unwrap();
    }

    /// Saves that the version is made like this from now on.
    pub(crate) fn rebuild(&mut self, run: &Run, build: Build) {
        let agent = &self.world.state[&Key::Agent(run.next.agent, Part::Head)];
        let agent = Agent::try_from(agent.clone()).unwrap();
        let rebuild = Record::Rebuild {
            boundary: agent.boundary,
            code: run.next.given.code,
            build,
        };
        self.world.save(rebuild).unwrap();
    }

    /// The files of the starts, with their names.
    pub(crate) fn files(&self) -> Vec<PathBuf> {
        let files = fs::read_dir(self.folder.path()).unwrap();
        files.map(|file| file.unwrap().path()).collect()
    }
}
