//! A machine with workers, on which the agents of a [`World`] run.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Instant;
use std::{env, fs};

use colossal_core::{
    AgentRef, BoundaryId, CodeVersion, Digest, Limits, Micros, Record, Run, Seed, Step, Time,
};
use colossal_loader::Code;
use colossal_node::Ran;
use colossal_steps::testing::{HOME, World};
use colossal_steps::{Chore, Done, Fault, Steps, Workshop};
use colossal_worker::{Compiled, Input, Job, Probe, Setup, Start, Task, Turn, compile, digest};
use rustix::event::{Timespec, poll};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

/// What a program of these tests comes to that loaded nothing.
const NOTHING: &str = r#"{"status":"done","effects":[]}"#;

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

fn setup(compiled: &Compiled, blank: Start) -> Setup {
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
        program: env::current_exe().unwrap(),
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

fn open(folder: &Path, most_bytes: u64) -> Steps {
    let engine = wat::parse_str(include_str!("engine.wat")).unwrap();
    let compiled = compile(&engine).unwrap();
    let blank = start(&compiled.blank);
    let workshop = Workshop {
        engine: hash(&engine),
        blank: blank.clone(),
        adapter: "an adapter".to_owned(),
        folder: folder.to_owned(),
        most_bytes,
    };
    Steps::open(setup(&compiled, blank), workshop).unwrap()
}

impl Site {
    pub(crate) fn new() -> Self {
        Self::with_room(u64::MAX)
    }

    pub(crate) fn with_room(most_bytes: u64) -> Self {
        let folder = tempfile::tempdir().unwrap();
        Self {
            world: World::new(1, Limits::NONE),
            steps: open(folder.path(), most_bytes),
            folder,
            done: VecDeque::new(),
        }
    }

    /// Another process, on the same disk.
    pub(crate) fn restart(&mut self) {
        self.steps = open(self.folder.path(), u64::MAX);
    }

    pub(crate) fn prepare(&mut self, text: &str) -> Result<Digest, Fault> {
        let ticket = self.steps.prepare(HOME, text.to_owned());
        loop {
            if let Some(prepared) = self.steps.take_prepared().pop() {
                assert_eq!(prepared.ticket, ticket);
                return prepared.start;
            }
            self.go_on();
        }
    }

    pub(crate) fn add(&mut self, text: &str) -> CodeVersion {
        let start = self.prepare(text).unwrap();
        self.world.add_program(start, text)
    }

    /// A new agent, and what it takes to run its first step.
    pub(crate) fn agent(&mut self, id: u128, code: CodeVersion) -> (AgentRef, Run) {
        let agent = self.world.make_agent(id, code, "1");
        let run = self.world.next_run(agent).unwrap();
        (agent, run)
    }

    /// Does what there is to do, or waits until there is something.
    pub(crate) fn go_on(&mut self) {
        let chores: Vec<Chore> = std::iter::from_fn(|| self.steps.take_chore()).collect();
        let is_busy = !chores.is_empty();
        for chore in chores {
            self.steps.did(chore.run());
        }
        if is_busy {
            self.steps.pump(&self.world.state).unwrap();
            return;
        }
        let left = self.steps.due().saturating_duration_since(Instant::now());
        let left = Timespec::try_from(left).unwrap();
        poll(&mut self.steps.poll_fds().collect::<Vec<_>>(), Some(&left)).unwrap();
        self.steps.pump(&self.world.state).unwrap();
    }

    pub(crate) fn wait(&mut self) -> Done {
        loop {
            self.done.extend(self.steps.take_done());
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

    /// The files of the starts, with their names.
    pub(crate) fn files(&self) -> Vec<std::path::PathBuf> {
        let files = fs::read_dir(self.folder.path()).unwrap();
        files.map(|file| file.unwrap().path()).collect()
    }
}
