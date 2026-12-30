//! A machine with locked workers, on which programs that `build.js` has bundled run. This program
//! plays the workers.

use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use colossal_core::{BoundaryId, Digest, Micros, Name, Seed, Time};
use colossal_loader::Code;
use colossal_steps::testing::{HOME, World};
use colossal_steps::{Steps, Workshop};
use colossal_worker::{Input, Job, Limits, Probe, Setup, Start, Task, Turn, compile};
use rustix::event::{Timespec, poll};
use sha2::Digest as _;
use sha2::Sha256;
use tempfile::TempDir;

use crate::{Result, built};

pub(crate) struct Site {
    pub(crate) steps: Steps,
    _folder: TempDir,
}

fn hash(bytes: &[u8]) -> Digest {
    Digest(Sha256::digest(bytes).into())
}

/// Opens what is in the bytes for reading only.
fn start(folder: &Path, memory: &[u8]) -> Result<Start> {
    let path = folder.join("blank");
    File::create(&path)?.write_all(memory)?;
    Ok(Start::new(File::open(path)?, hash(memory)))
}

impl Site {
    pub(crate) fn new() -> Result<Self> {
        let folder = tempfile::tempdir()?;
        let engine = fs::read(built("engine.wasm"))?;
        let compiled = compile(&engine)?;
        let code = folder.path().join("engine");
        fs::write(&code, &compiled.code)?;
        let blank = start(folder.path(), &compiled.blank)?;
        let setup = Setup {
            program: env::current_exe()?,
            code: Code::open(&code, hash(&compiled.code).0)?,
            processors: 4,
            workers: 40,
            probe: probe(blank.clone()),
        };
        let starts = folder.path().join("starts");
        fs::create_dir(&starts)?;
        let workshop = Workshop {
            engine: hash(&engine),
            blank,
            adapter: fs::read_to_string(built("adapter.js"))?,
            folder: starts,
            most_bytes: u64::MAX,
        };
        Ok(Self {
            steps: Steps::open(setup, workshop)?,
            _folder: folder,
        })
    }

    /// Adds a program whose start this machine has made.
    pub(crate) fn add(&mut self, world: &mut World, name: &str) -> Result<Name> {
        let text = fs::read_to_string(built(&format!("{name}.js")))?;
        self.steps.prepare(&world.state, HOME, text.clone())?;
        loop {
            if let Some(prepared) = self.steps.take_prepared().pop() {
                return Ok(world.add_program(prepared.build?, &text));
            }
            self.go_on(&world.state)?;
        }
    }

    /// Does what there is to do, or waits until there is something.
    pub(crate) fn go_on(&mut self, rows: &colossal_core::testing::State) -> Result<()> {
        while let Some(chore) = self.steps.take_chore() {
            self.steps.did(chore.run());
        }
        let left = self.steps.due().saturating_duration_since(Instant::now());
        let left = Timespec::try_from(left)?;
        poll(&mut self.steps.poll_fds().collect::<Vec<_>>(), Some(&left))?;
        Ok(self.steps.pump(rows)?)
    }
}

/// The engine alone, which fails since it has no agent. It does so everywhere in the same way.
fn probe(blank: Start) -> Probe {
    let next = Input {
        time: Time(1),
        seed: Seed([0; 32]),
        events: vec!["{}".to_owned()],
    };
    let past = Vec::new();
    Probe {
        job: Job {
            boundary: BoundaryId(0),
            start: blank,
            limits: Limits {
                memory: 1 << 20,
                time: Micros(1_000_000),
            },
            task: Task::Run(Turn { past, next }),
        },
        digest: Digest([0; 32]),
    }
}
