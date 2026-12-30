//! The node's side: which worker runs what, and what happens when one dies.
//!
//! - A worker works for one boundary and one start, and is never given to another.
//! - A task whose worker dies or passes a limit runs once more, in a new worker. If that one goes
//!   the same way, the pool says so and goes on.
//! - Nothing here waits. The caller polls [`Pool::poll_fds`] until [`Pool::due`], and then calls
//!   [`Pool::pump`].

use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{fmt, io, mem};

use colossal_core::{BoundaryId, Digest, Micros};
use colossal_loader::Code;
use rustix::event::PollFd;
use sha2::{Digest as _, Sha256};

use crate::outcome::Ran;
use crate::turn::Turn;
use crate::wire::{MAX_REQUEST, texts_size};

mod process;
mod queue;
#[cfg(test)]
mod tests;
mod worker;

use process::Process;
use queue::Queue;
use worker::{Finish, Owner, Work, Worker};

/// A task that has been out for longer gives way: others may start beside it, and the system shares
/// the processors between them. So nobody waits for a task that is long, or that hangs.
const GIVES_WAY: Duration = Duration::from_millis(5);
/// How many tasks may be out for each processor, counting those that gave way.
const MOST_OUT: usize = 4;
const PROBE_EVERY: Duration = Duration::from_secs(10);
/// So many failed probes in a row are no accident.
const SICK: u32 = 2;

/// What a pool works with.
#[derive(Debug)]
pub struct Setup {
    /// The `worker` program.
    pub program: PathBuf,
    /// The engine's machine code.
    pub code: Code,
    pub processors: usize,
    /// The most processes at once, idle ones included. Busy ones may be more.
    pub workers: usize,
    pub probe: Probe,
}

/// A step of our own and what it comes to. It runs every ten seconds, each time in a new worker.
/// Customers can make their own code crash, but not this.
#[derive(Debug)]
pub struct Probe {
    pub job: Job,
    pub digest: Digest,
}

/// The memory that a customer's program begins with. Only a clone is equal to it: a file that was
/// made again has the same hash, but may be there because the first one was damaged.
#[derive(Clone, Debug)]
pub struct Start {
    hash: Digest,
    file: Arc<File>,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub boundary: BoundaryId,
    pub start: Start,
    pub limits: Limits,
    pub task: Task,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// What the program may have on top of the memory that it begins with, in bytes.
    pub memory: u64,
    /// Processor time for the whole task, so for running the turn again as well.
    pub time: Micros,
}

#[derive(Clone, Debug)]
pub enum Task {
    Run(Turn),
    /// Makes a start from the scripts of a program. The job's own start is the blank one that came
    /// with the engine's code.
    Load(Vec<String>),
}

/// Names a job until it is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ticket(u64);

#[derive(Debug)]
pub struct Done {
    pub ticket: Ticket,
    /// The processor time of the whole task, as the system counted it, and so what it takes to run
    /// the turn again. None if it crashed or wasn't run.
    pub ran: Micros,
    /// What the new step logged, for the author of the code. After a crash, up to there.
    pub log: Vec<String>,
    pub end: End,
}

#[derive(Debug)]
pub enum End {
    Ran(Ran),
    /// This step of the past came to something else than before.
    Diverged {
        step: usize,
        outcomes: Vec<String>,
    },
    /// The new start.
    Loaded(Vec<u8>),
    /// The task ended two workers.
    Crashed(Crash),
    /// No worker could be started. The task did nothing, and is not at fault.
    NotRun,
}

/// What ended a worker.
#[derive(Debug, thiserror::Error)]
pub enum Crash {
    #[error("the process ended{}", .0.map(|status| format!(": {status}")).unwrap_or_default())]
    Died(Option<ExitStatus>),
    #[error("it used all of its processor time")]
    OverTime,
    #[error("it neither used its time nor answered")]
    Silent,
    /// The engine gave up, such as over a script that throws while it loads.
    #[error("{0}")]
    Broke(String),
    #[error("it sent garbage: {0}")]
    Garbage(String),
    #[error("its turn, or state that it read, is over 64 MB")]
    TooLarge,
}

/// Whose a task is, and whether it is the first try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    First(Ticket),
    Again(Ticket),
    Probe,
}

pub struct Pool {
    setup: Setup,
    workers: Vec<Worker>,
    /// Killed, but the system hasn't cleaned them up yet.
    dying: Vec<Process>,
    queue: Queue<(Ticket, Job)>,
    done: Vec<Done>,
    tickets: u64,
    next_probe: Instant,
    failed_probes: u32,
}

impl PartialEq for Start {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.file, &other.file)
    }
}

impl Eq for Start {}

impl Start {
    /// `hash` has to be that of the file's bytes, which must not change any more: programs run from
    /// the file itself, not from a copy. So only the node may be able to write to it. It is handed
    /// to workers, so it must not be open for writing.
    pub fn new(file: File, hash: Digest) -> Self {
        Self {
            hash,
            file: Arc::new(file),
        }
    }

    /// Whether the file still has the hash that it should have. Workers trust it, so whoever wants
    /// to blame a program looks here first. It waits for the disk.
    pub fn is_whole(&self) -> io::Result<bool> {
        let mut hash = Sha256::new();
        let mut piece = vec![0; 1 << 20];
        let mut place = 0;
        loop {
            let len = self.file.read_at(&mut piece, place)?;
            if len == 0 {
                return Ok(Digest(hash.finalize().into()) == self.hash);
            }
            hash.update(&piece[..len]);
            place += len as u64;
        }
    }
}

impl Job {
    fn time(&self) -> Duration {
        Duration::from_micros(self.limits.time.0)
    }

    fn fits(&self) -> bool {
        let size = match &self.task {
            Task::Run(turn) => turn.size(),
            Task::Load(scripts) => texts_size(scripts),
        };
        size <= MAX_REQUEST
    }
}

impl Pool {
    pub fn new(setup: Setup) -> Self {
        Self {
            setup,
            workers: Vec::new(),
            dying: Vec::new(),
            queue: Queue::new(),
            done: Vec::new(),
            tickets: 0,
            next_probe: Instant::now(),
            failed_probes: 0,
        }
    }

    /// Runs the job at once if there is room, and otherwise when its boundary's turn comes.
    pub fn start(&mut self, job: Job) -> Ticket {
        self.start_at(Instant::now(), job)
    }

    fn start_at(&mut self, now: Instant, job: Job) -> Ticket {
        self.tickets += 1;
        let ticket = Ticket(self.tickets);
        if job.fits() {
            self.queue.push(job.boundary, (ticket, job));
            self.dispatch(now);
        } else {
            self.finish(ticket, End::Crashed(Crash::TooLarge));
        }
        ticket
    }

    /// Whether this machine fails at programs of our own, and should leave the work to others.
    pub fn is_sick(&self) -> bool {
        self.failed_probes >= SICK
    }

    pub fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        self.workers.iter().filter_map(Worker::poll_fd)
    }

    /// When to call [`Self::pump`] even if no worker has said anything.
    pub fn due(&self) -> Instant {
        let now = Instant::now();
        if !self.done.is_empty() {
            return now;
        }
        let workers = self.workers.iter().map(Worker::due);
        let places = self
            .busy()
            .map(|work| work.began + GIVES_WAY)
            .filter(|gives_way| !self.queue.is_empty() && *gives_way > now);
        workers.chain(places).fold(self.next_probe, Instant::min)
    }

    /// Hears what the workers have to say, ends those that passed a limit, and starts what has room
    /// now. `read` gives the state that a program asks for, as `engine/README.md` describes, or
    /// none if there is none. Its time counts as the program's.
    pub fn pump(&mut self, read: impl FnMut(Ticket, &str) -> Option<String>) -> Vec<Done> {
        self.pump_at(Instant::now(), read)
    }

    fn pump_at(
        &mut self,
        now: Instant,
        mut read: impl FnMut(Ticket, &str) -> Option<String>,
    ) -> Vec<Done> {
        self.dying.retain_mut(|process| process.ended().is_none());
        let mut read = |purpose: &Purpose, what: &str| match purpose {
            Purpose::First(ticket) | Purpose::Again(ticket) => read(*ticket, what),
            Purpose::Probe => None,
        };
        for index in (0..self.workers.len()).rev() {
            let worker = &mut self.workers[index];
            if let Some((work, finish)) = worker.advance(now, &mut read) {
                if worker.is_spent(now) || !matches!(finish, Finish::Answered { .. }) {
                    self.end_worker(index);
                }
                self.settle(work, finish, now);
            } else if worker.is_spent(now) {
                self.end_worker(index);
            }
        }
        if now >= self.next_probe && self.busy().all(|work| work.purpose != Purpose::Probe) {
            self.next_probe = now + PROBE_EVERY;
            self.launch(Purpose::Probe, self.setup.probe.job.clone(), now);
        }
        self.dispatch(now);
        mem::take(&mut self.done)
    }

    fn busy(&self) -> impl Iterator<Item = &Work> {
        self.workers.iter().filter_map(Worker::work)
    }

    /// Decides what comes of a task that has ended for its worker.
    fn settle(&mut self, work: Box<Work>, finish: Finish, now: Instant) {
        self.queue.charge(work.job.boundary, now - work.began);
        match (work.purpose, finish) {
            (Purpose::Probe, finish) => {
                let expected = self.setup.probe.digest;
                let is_well = matches!(
                    finish,
                    Finish::Answered { end: End::Ran(ran), .. } if ran.digest == expected
                );
                self.failed_probes = if is_well { 0 } else { self.failed_probes + 1 };
            }
            (
                Purpose::First(ticket) | Purpose::Again(ticket),
                Finish::Answered { end, ran, log },
            ) => {
                self.done.push(Done {
                    ticket,
                    ran,
                    log,
                    end,
                });
            }
            (Purpose::First(ticket), Finish::Crashed(..) | Finish::NotRun) => {
                self.launch(Purpose::Again(ticket), work.job, now);
            }
            (Purpose::Again(ticket), Finish::Crashed(crash, log)) => {
                self.done.push(Done {
                    ticket,
                    ran: Micros(0),
                    log,
                    end: End::Crashed(crash),
                });
            }
            (Purpose::Again(ticket), Finish::NotRun) => self.finish(ticket, End::NotRun),
        }
    }

    fn finish(&mut self, ticket: Ticket, end: End) {
        self.done.push(Done {
            ticket,
            ran: Micros(0),
            log: Vec::new(),
            end,
        });
    }

    fn dispatch(&mut self, now: Instant) {
        while !self.queue.is_empty() && self.has_place(now) {
            let mut running = HashMap::new();
            for work in self.busy() {
                *running.entry(work.job.boundary).or_default() += 1;
            }
            let Some((ticket, job)) = self.queue.pop(&running, self.setup.processors) else {
                return;
            };
            self.launch(Purpose::First(ticket), job, now);
        }
    }

    fn has_place(&self, now: Instant) -> bool {
        let processors = self.setup.processors;
        let short = self.busy().filter(|work| now < work.began + GIVES_WAY);
        short.count() < processors && self.busy().count() < MOST_OUT * processors
    }

    /// Gives the job to an idle worker of its owner. A second try and a probe get a new one.
    fn launch(&mut self, purpose: Purpose, job: Job, now: Instant) {
        let mut work = Work::new(purpose, job, now);
        let owner = Owner::of(&work.job);
        while matches!(purpose, Purpose::First(_))
            && let Some(index) = self
                .workers
                .iter()
                .position(|worker| worker.is_idle_for(&owner))
        {
            match self.workers[index].give(work, now) {
                Ok(()) => return,
                Err(back) => {
                    self.end_worker(index);
                    work = back;
                }
            }
        }
        self.make_room();
        match Worker::start(&self.setup.program, &self.setup.code, work) {
            Ok(worker) => self.workers.push(worker),
            // The system has no room for a process. To try again at once wouldn't help.
            Err(work) => match purpose {
                Purpose::First(ticket) | Purpose::Again(ticket) => {
                    self.finish(ticket, End::NotRun);
                }
                Purpose::Probe => self.settle(work, Finish::NotRun, now),
            },
        }
    }

    /// Ends the worker that has been idle for longest if there are too many.
    fn make_room(&mut self) {
        if self.workers.len() < self.setup.workers {
            return;
        }
        let idle = self.workers.iter().enumerate();
        let idle = idle.filter_map(|(index, worker)| Some((worker.idle_since()?, index)));
        if let Some((_, index)) = idle.min() {
            self.end_worker(index);
        }
    }

    fn end_worker(&mut self, index: usize) {
        let mut process = self.workers.swap_remove(index).into_process();
        process.kill();
        self.dying.push(process);
    }
}

impl fmt::Debug for Pool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Pool")
            .field("workers", &self.workers.len())
            .field("busy", &self.busy().count())
            .field("failed_probes", &self.failed_probes)
            .finish_non_exhaustive()
    }
}
