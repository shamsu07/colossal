//! Agents' steps, on their way from the node to a worker and back.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use colossal_core::{BoundaryId, Build, Micros};
use colossal_node::{JobId, Node, Ran};
use colossal_steps::{Chore, Did, Fault, Prepared, Steps, Ticket, Workshop};
use colossal_worker::{Job, Limits, Setup, Task, Turn};
use rustix::event::PollFd;

use super::Result;
use super::engine::Engine;
use super::handle::NewProgram;
use super::watch::Watcher;

/// What it takes to run agents' programs.
#[derive(Clone, Debug)]
pub struct Workers {
    /// The `worker` program.
    pub program: PathBuf,
    pub engine: Engine,
    /// How many processors run steps.
    pub processors: usize,
    /// The most processes at once, idle ones included. Busy ones may be more.
    pub processes: usize,
    /// The bytes on disk for what programs begin with. It is made again if it isn't there.
    pub starts: u64,
}

/// What the probe may take. It needs far less, but the computer may be busy.
const PROBE: Limits = Limits {
    memory: 16 << 20,
    time: Micros(1_000_000),
};

/// Hears whether a program loads, and what this machine's engine makes of it.
pub(super) type Preparer = Box<dyn FnOnce(Result<Build, Fault>) + Send>;

/// The jobs that this machine's workers have.
pub(super) struct Shift {
    steps: Steps,
    jobs: BTreeMap<Ticket, JobId>,
    preparers: BTreeMap<Ticket, Preparer>,
}

/// The engine and the starts of programs are kept in `directory`.
pub(super) fn open_steps(directory: &Path, workers: Workers) -> io::Result<Steps> {
    let engine = workers.engine.open(directory.join("engine"))?;
    let probe = colossal_worker::Probe {
        job: Job {
            boundary: BoundaryId(0),
            start: engine.probe,
            limits: PROBE,
            task: Task::Run(Turn {
                past: Vec::new(),
                next: engine.input,
            }),
        },
        digest: engine.digest,
    };
    let setup = Setup {
        program: workers.program,
        code: engine.code,
        processors: workers.processors,
        workers: workers.processes,
        probe,
    };
    let workshop = Workshop {
        engine: engine.hash,
        blank: engine.blank,
        adapter: engine.adapter,
        folder: directory.join("starts"),
        most_bytes: workers.starts,
    };
    Steps::open(setup, workshop)
}

impl Shift {
    pub(super) fn open(directory: &Path, workers: Workers) -> io::Result<Self> {
        Ok(Self {
            steps: open_steps(directory, workers)?,
            jobs: BTreeMap::new(),
            preparers: BTreeMap::new(),
        })
    }

    pub(super) fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        self.steps.poll_fds()
    }

    /// Whether the workers fail even at a program of ours.
    pub(super) fn is_sick(&self) -> bool {
        self.steps.is_sick()
    }

    pub(super) fn due(&self) -> Instant {
        self.steps.due()
    }

    /// Finds out whether a program of this boundary loads.
    pub(super) fn prepare(&mut self, node: &Node, program: NewProgram) -> io::Result<()> {
        let NewProgram { owner, text, then } = program;
        let ticket = self.steps.prepare(node.rows(), owner, text)?;
        self.preparers.insert(ticket, then);
        Ok(())
    }

    /// Tells the node and others what the workers have done.
    pub(super) fn hear(&mut self, node: &mut Node, watcher: &mut Watcher) -> io::Result<()> {
        self.steps.pump(node.rows())?;
        for done in self.steps.take_done() {
            if let Some(job) = self.jobs.remove(&done.ticket) {
                watcher.step(node.rows(), done.log, &done.ran)?;
                node.ran(job, done.ran);
            }
        }
        for Prepared { ticket, build } in self.steps.take_prepared() {
            if let Some(then) = self.preparers.remove(&ticket) {
                then(build);
            }
        }
        Ok(())
    }

    /// Takes as many jobs from the node as the workers have room for.
    pub(super) fn begin(&mut self, node: &mut Node) -> Result<()> {
        while self.steps.has_room()
            && let Some(job) = node.take_job()?
        {
            match self.steps.start(node.rows(), &job.run)? {
                Some(ticket) => {
                    self.jobs.insert(ticket, job.id);
                }
                None => node.ran(job.id, Ran::NotRun),
            }
        }
        Ok(())
    }

    /// Nobody wants to know any more what comes of this job.
    pub(super) fn forget(&mut self, job: JobId) {
        for (ticket, _) in self.jobs.extract_if(.., |_, id| *id == job) {
            self.steps.forget(ticket);
        }
    }

    pub(super) fn take_chore(&mut self) -> Option<Chore> {
        self.steps.take_chore()
    }

    pub(super) fn did(&mut self, did: Did) {
        self.steps.did(did);
    }
}
