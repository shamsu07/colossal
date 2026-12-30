//! What the tests stand on: a pool with an engine that does what an event says, and a caller that
//! waits for its jobs.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use colossal_core::{BoundaryId, Digest, Effect, Micros, Seed, Time};
use colossal_loader::Code;
use colossal_worker::{
    Asked, Compiled, Done, End, Input, Job, Limits, Pool, Probe, Ran, Setup, Start, Tag, Task,
    Ticket, Turn, Wait, compile, digest,
};
use rustix::event::{Timespec, poll};
use sha2::{Digest as _, Sha256};

/// What the engine answers to "c" when it is asked first, and what a turn goes on with.
pub(crate) const FIRST: &str = r#"{"status":"open","effects":[{"cancel":{"ask":1}}]}"#;
pub(crate) const SECOND: &str = r#"{"status":"open","effects":[{"cancel":{"ask":2}}]}"#;

pub(crate) const PROGRAM: &str = env!("CARGO_BIN_EXE_worker");

pub(crate) struct World {
    pub(crate) pool: Pool,
    pub(crate) blank: Start,
    pub(crate) state: BTreeMap<String, String>,
}

pub(crate) fn engine() -> Compiled {
    let wasm = wat::parse_str(include_str!("engine.wat")).unwrap();
    compile(&wasm).unwrap()
}

pub(crate) fn hash(bytes: &[u8]) -> Digest {
    Digest(Sha256::digest(bytes).into())
}

/// A file that is only open for reading.
pub(crate) fn start(memory: &[u8]) -> Start {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(memory).unwrap();
    Start::new(File::open(file.path()).unwrap(), hash(memory))
}

pub(crate) fn code(compiled: &Compiled) -> Code {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("engine");
    fs::write(&path, &compiled.code).unwrap();
    Code::open(&path, hash(&compiled.code).0).unwrap()
}

pub(crate) fn input(events: &[&str]) -> Input {
    Input {
        time: Time(1_000),
        seed: Seed([7; 32]),
        events: events.iter().map(|&event| event.to_owned()).collect(),
    }
}

/// A turn whose steps so far were these events, and came to these outcomes.
pub(crate) fn turn(past: &[(&str, &str)], next: &[&str]) -> Task {
    let past = past
        .iter()
        .map(|&(event, outcome)| (input(&[event]), digest(&[outcome.to_owned()])));
    Task::Run(Turn {
        past: past.collect(),
        next: input(next),
    })
}

pub(crate) fn job(boundary: u64, start: &Start, task: Task) -> Job {
    Job {
        boundary: BoundaryId(boundary),
        start: start.clone(),
        limits: Limits {
            memory: 64 << 20,
            time: Micros(1_000_000),
        },
        task,
    }
}

impl World {
    pub(crate) fn new(processors: usize) -> Self {
        Self::with(Path::new(PROGRAM), processors, "c")
    }

    /// `probe` is the event of our own program, which should come to [`FIRST`].
    pub(crate) fn with(program: &Path, processors: usize, probe: &str) -> Self {
        Self::of(&engine(), program, processors, probe)
    }

    pub(crate) fn of(compiled: &Compiled, program: &Path, processors: usize, probe: &str) -> Self {
        let blank = start(&compiled.blank);
        let probe = Probe {
            job: job(0, &blank, turn(&[], &[probe])),
            digest: digest(&[FIRST.to_owned()]),
        };
        let setup = Setup {
            program: program.to_owned(),
            code: code(compiled),
            processors,
            workers: 4_000,
            probe,
        };
        Self {
            pool: Pool::new(setup),
            blank,
            state: BTreeMap::new(),
        }
    }

    /// Waits for something to happen, and returns what is done.
    pub(crate) fn wait(&mut self) -> Vec<Done> {
        let left = self.pool.due().saturating_duration_since(Instant::now());
        let left = Timespec::try_from(left).unwrap();
        poll(&mut self.pool.poll_fds().collect::<Vec<_>>(), Some(&left)).unwrap();
        self.pool.pump(|_, what| self.state.get(what).cloned())
    }

    pub(crate) fn run_all(&mut self, jobs: Vec<Job>) -> Vec<Done> {
        let tickets: Vec<_> = jobs.into_iter().map(|job| self.pool.start(job)).collect();
        let mut done: HashMap<Ticket, Done> = HashMap::new();
        while done.len() < tickets.len() {
            done.extend(self.wait().into_iter().map(|done| (done.ticket, done)));
        }
        tickets
            .iter()
            .map(|ticket| done.remove(ticket).unwrap())
            .collect()
    }

    pub(crate) fn run(&mut self, job: Job) -> Done {
        self.run_all(vec![job]).remove(0)
    }

    /// Runs one step of a boundary's agent that begins from the blank start.
    pub(crate) fn step(&mut self, boundary: u64, task: Task) -> Done {
        self.run(job(boundary, &self.blank.clone(), task))
    }
}

/// The number in what the engine of these tests asks for.
pub(crate) fn tag(asked: &Asked) -> u64 {
    let Asked::Effect(Effect::Cancel { tag }) = asked else {
        panic!("{asked:?}");
    };
    match Wait::of(tag) {
        Some(Wait::Ask(Tag::Number(tag))) => tag,
        other => panic!("{other:?}"),
    }
}

pub(crate) fn ran(done: Done) -> Ran {
    match done.end {
        End::Ran(ran) => ran,
        other => panic!("{other:?}"),
    }
}
