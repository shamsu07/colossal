//! One worker and what it is doing. All of its transitions are here.

use std::path::Path;
use std::time::{Duration, Instant};
use std::{io, mem};

use colossal_core::{BoundaryId, Digest, Micros};
use colossal_loader::Code;
use rustix::event::PollFd;

use super::process::{Connection, Process};
use super::{Crash, End, Job, Purpose, Task};
use crate::outcome::Ran;
use crate::wire::{self, Awaited, LOG_ROOM, MAX_REQUEST, Reply, log_cost};

/// How long a worker may take to lock itself down, and a task to end without using its time. Only
/// one that has left the engine, or a stalled machine, takes longer.
pub(super) const SILENCE: Duration = Duration::from_secs(10);
/// How long a worker is kept with nothing to do, and at most.
pub(super) const IDLE: Duration = Duration::from_secs(30);
pub(super) const LIFE: Duration = Duration::from_hours(1);
/// Time isn't read more often than this.
const TICK: Duration = Duration::from_millis(1);

/// Answers what a program reads of its state.
type Read<'a> = &'a mut dyn FnMut(&Purpose, &str) -> Option<String>;

/// Whom a worker belongs to. It never works for anybody else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Owner {
    boundary: BoundaryId,
    start: Digest,
    memory: u64,
}

pub(super) struct Worker {
    owner: Owner,
    process: Process,
    born: Instant,
    stage: Stage,
}

enum Stage {
    /// Locks itself down. It is sent its task when it has, so that it can't have read any of it
    /// before, and so that its time counts from there.
    Starting(Box<Work>),
    /// `before` is the time that the process had used when it began.
    Working { work: Box<Work>, before: Duration },
    /// Paused, so that code that took the process over gets no time that nobody counts.
    Idle { since: Instant },
}

/// A task on its way.
pub(super) struct Work {
    pub(super) purpose: Purpose,
    pub(super) job: Job,
    pub(super) began: Instant,
    /// When its time has to be looked at.
    due: Instant,
    /// What the node took to read its state, which counts as its own time.
    reading: Duration,
    log: Vec<String>,
    log_room: usize,
}

/// How a task ended for its worker.
pub(super) enum Finish {
    Answered {
        end: End,
        ran: Micros,
        log: Vec<String>,
    },
    Crashed(Crash, Vec<String>),
    /// The worker never came as far as to read anything, which is no fault of the task.
    NotRun,
}

impl Owner {
    pub(super) fn of(job: &Job) -> Self {
        Self {
            boundary: job.boundary,
            start: job.start.hash,
            memory: job.limits.memory,
        }
    }
}

impl Work {
    pub(super) fn new(purpose: Purpose, job: Job, now: Instant) -> Box<Self> {
        Box::new(Self {
            purpose,
            job,
            began: now,
            due: now + SILENCE,
            reading: Duration::ZERO,
            log: Vec::new(),
            log_room: LOG_ROOM,
        })
    }

    fn request(&self) -> Vec<u8> {
        match &self.job.task {
            Task::Run(turn) => wire::encode_run(turn),
            Task::Load(scripts) => wire::encode_load(scripts),
        }
    }

    fn awaited(&self) -> Awaited {
        match &self.job.task {
            Task::Run(_) => Awaited::Run,
            Task::Load(_) => Awaited::Load,
        }
    }

    fn add_to_log(&mut self, line: String) -> Result<(), Crash> {
        self.log_room = self
            .log_room
            .checked_sub(log_cost(&line))
            .ok_or_else(|| Crash::Garbage("more of a log than it may send".to_owned()))?;
        self.log.push(line);
        Ok(())
    }

    /// Fails if the reply isn't one to this task.
    fn end(&self, reply: Reply) -> Result<End, Crash> {
        let end = match (&self.job.task, reply) {
            (Task::Run(turn), Reply::Ran(outcomes)) if outcomes.len() == turn.next.events.len() => {
                let ran = Ran::parse(&outcomes);
                ran.map(End::Ran)
                    .map_err(|error| Crash::Garbage(error.to_string()))?
            }
            (Task::Run(turn), Reply::Diverged { step, outcomes }) if step < turn.past.len() => {
                End::Diverged { step, outcomes }
            }
            (Task::Load(_), Reply::Loaded(start)) => End::Loaded(start),
            _ => return Err(Crash::Garbage("a reply out of turn".to_owned())),
        };
        Ok(end)
    }

    /// The state that the program asked for, as a request to its worker.
    fn read(&mut self, what: &str, read: Read<'_>) -> Result<Vec<u8>, Crash> {
        let asked = Instant::now();
        let state = read(&self.purpose, what);
        self.reading += asked.elapsed();
        match state {
            Some(state) if state.len() > MAX_REQUEST => Err(Crash::TooLarge),
            Some(state) => Ok(wire::encode_state(Some(&state))),
            None => Ok(wire::encode_state(None)),
        }
    }

    /// When to look at the time again, if it has used so much of it.
    fn next_due(&self, used: Duration, now: Instant) -> Result<Instant, Crash> {
        let limit = self.job.time();
        let silent = self.began + limit + SILENCE;
        let left = limit.saturating_sub(used);
        if left.is_zero() {
            Err(Crash::OverTime)
        } else if now >= silent {
            Err(Crash::Silent)
        } else {
            // It can't have used the rest before this.
            Ok((now + left.max(TICK)).min(silent))
        }
    }
}

impl Worker {
    /// Starts a process for this work, and gives it back if the system can't.
    pub(super) fn start(program: &Path, code: &Code, work: Box<Work>) -> Result<Self, Box<Work>> {
        let owner = Owner::of(&work.job);
        match Process::start(program, code, &work.job.start.file, owner.memory) {
            Ok(process) => Ok(Self {
                owner,
                process,
                born: work.began,
                stage: Stage::Starting(work),
            }),
            Err(_) => Err(work),
        }
    }

    /// Gives an idle worker its next work, and gives it back if the worker has died meanwhile, or
    /// has said something that nobody asked for.
    pub(super) fn give(&mut self, work: Box<Work>, now: Instant) -> Result<(), Box<Work>> {
        if !self.process.is_quiet() || self.process.resume().is_err() {
            return Err(work);
        }
        self.begin(work, now)
    }

    /// From here on, what the process uses is this work's.
    fn begin(&mut self, mut work: Box<Work>, now: Instant) -> Result<(), Box<Work>> {
        let used = self.process.used();
        let sent = used.and_then(|used| self.process.send(work.request()).map(|()| used));
        let Ok(before) = sent else {
            return Err(work);
        };
        work.due = now + work.job.time();
        self.stage = Stage::Working { work, before };
        Ok(())
    }

    pub(super) fn is_idle_for(&self, owner: Owner) -> bool {
        self.owner == owner && matches!(self.stage, Stage::Idle { .. })
    }

    pub(super) fn idle_since(&self) -> Option<Instant> {
        match &self.stage {
            Stage::Idle { since } => Some(*since),
            Stage::Starting(_) | Stage::Working { .. } => None,
        }
    }

    /// Whether it has been kept for as long as it may, with nothing to do or at all.
    pub(super) fn is_spent(&self, now: Instant) -> bool {
        self.idle_since()
            .is_some_and(|since| now >= since + IDLE || now >= self.born + LIFE)
    }

    pub(super) fn work(&self) -> Option<&Work> {
        match &self.stage {
            Stage::Starting(work) | Stage::Working { work, .. } => Some(work),
            Stage::Idle { .. } => None,
        }
    }

    pub(super) fn poll_fd(&self) -> Option<PollFd<'_>> {
        self.work().map(|_| self.process.poll_fd())
    }

    /// When something has to happen here without a word from the worker.
    pub(super) fn due(&self) -> Instant {
        match &self.stage {
            Stage::Starting(work) | Stage::Working { work, .. } => work.due,
            Stage::Idle { since } => (*since + IDLE).min(self.born + LIFE),
        }
    }

    /// Hears what the worker says and looks at its time. Returns its work once that has ended. If
    /// it was answered the worker is idle, and otherwise of no more use.
    pub(super) fn advance(&mut self, now: Instant, read: Read<'_>) -> Option<(Box<Work>, Finish)> {
        match mem::replace(&mut self.stage, Stage::Idle { since: now }) {
            Stage::Idle { since } => {
                self.stage = Stage::Idle { since };
                None
            }
            Stage::Starting(work) => self.await_start(work, now),
            Stage::Working { work, before } => self.await_end(work, before, now, read),
        }
    }

    fn await_start(&mut self, work: Box<Work>, now: Instant) -> Option<(Box<Work>, Finish)> {
        let connection = self.process.exchange();
        match (self.process.take_reply(Awaited::Ready), connection) {
            (Ok(Some(Reply::Ready)), _) => {
                let work = self.begin(work, now).err()?;
                Some((work, Finish::NotRun))
            }
            (Ok(None), Ok(Connection::Open)) if now < work.due => {
                self.stage = Stage::Starting(work);
                None
            }
            _ => Some((work, Finish::NotRun)),
        }
    }

    fn await_end(
        &mut self,
        mut work: Box<Work>,
        before: Duration,
        now: Instant,
        read: Read<'_>,
    ) -> Option<(Box<Work>, Finish)> {
        let finish = match self.hear(&mut work, before, now, read) {
            Ok(None) => {
                self.stage = Stage::Working { work, before };
                return None;
            }
            Ok(Some((end, ran))) => Finish::Answered {
                end,
                ran: Micros(u64::try_from(ran.as_micros()).unwrap_or(u64::MAX)),
                log: mem::take(&mut work.log),
            },
            Err(crash) => Finish::Crashed(crash, mem::take(&mut work.log)),
        };
        Some((work, finish))
    }

    /// Returns the answer to the work and the time that it took, once there is one.
    fn hear(
        &mut self,
        work: &mut Work,
        before: Duration,
        now: Instant,
        read: Read<'_>,
    ) -> Result<Option<(End, Duration)>, Crash> {
        let connection = self.process.exchange().unwrap_or(Connection::Closed);
        let awaited = work.awaited();
        while let Some(reply) = self
            .process
            .take_reply(awaited)
            .map_err(|error| garbage(&error))?
        {
            match reply {
                Reply::Log(line) => work.add_to_log(line)?,
                Reply::Read(what) => {
                    let state = work.read(&what, read)?;
                    self.process.send(state).map_err(|error| garbage(&error))?;
                }
                Reply::Broke(reason) => return Err(Crash::Broke(reason)),
                Reply::Ready | Reply::Ran(_) | Reply::Diverged { .. } | Reply::Loaded(_) => {
                    let end = work.end(reply)?;
                    self.process.pause().map_err(|_| self.death())?;
                    return Ok(Some((end, self.used(work, before)?)));
                }
            }
        }
        if connection == Connection::Closed {
            return Err(self.death());
        }
        if now >= work.due {
            work.due = work.next_due(self.used(work, before)?, now)?;
        }
        Ok(None)
    }

    /// The processor time of the work, and the node's own for it.
    fn used(&mut self, work: &Work, before: Duration) -> Result<Duration, Crash> {
        let used = self.process.used().map_err(|_| self.death())?;
        Ok(used.saturating_sub(before) + work.reading)
    }

    fn death(&mut self) -> Crash {
        Crash::Died(self.process.ended())
    }

    pub(super) fn into_process(self) -> Process {
        self.process
    }
}

fn garbage(error: &io::Error) -> Crash {
    Crash::Garbage(error.to_string())
}

#[cfg(test)]
impl Worker {
    /// A worker that has had work and waits for more.
    pub(super) fn resting(program: &Path, code: &Code, job: &Job, since: Instant) -> Self {
        let work = Work::new(Purpose::Probe, job.clone(), since);
        let mut worker = Self::start(program, code, work).ok().expect("it starts");
        worker.stage = Stage::Idle { since };
        worker
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::super::tests::job;
    use super::*;

    #[test]
    fn a_worker_that_spoke_while_it_was_idle_gets_no_more_work() {
        let now = Instant::now();
        let job = job(1);
        let work = || Work::new(Purpose::Probe, job.clone(), now);
        for (said, is_kept) in [(&b""[..], true), (b"x", false)] {
            let (process, mut other_end) = Process::silent();
            other_end.write_all(said).unwrap();
            let mut worker = Worker {
                owner: Owner::of(&job),
                process,
                born: now,
                stage: Stage::Idle { since: now },
            };
            assert_eq!(worker.give(work(), now).is_ok(), is_kept);
        }
    }

    /// An idle worker of a process that does nothing.
    fn idle(born: Instant, since: Instant) -> Worker {
        Worker {
            owner: Owner::of(&job(1)),
            process: Process::silent().0,
            born,
            stage: Stage::Idle { since },
        }
    }

    #[test]
    fn a_worker_that_is_never_idle_for_long_ends_after_an_hour() {
        let born = Instant::now();
        let late = born + LIFE.saturating_sub(TICK);
        let worker = idle(born, late);
        assert_eq!(worker.due(), late + TICK);
        assert!(!worker.is_spent(late));
        assert!(worker.is_spent(late + TICK));
    }

    #[test]
    fn the_time_to_read_state_counts() {
        let now = Instant::now();
        let mut work = Work::new(Purpose::Probe, job(1), now);
        let nap = Duration::from_millis(20);
        work.read("name", &mut |_, _| {
            std::thread::sleep(nap);
            None
        })
        .unwrap();
        assert!(work.reading >= nap);
        // More than the process can have used since.
        let before = LIFE;
        let used = idle(now, now).used(&work, before).unwrap();
        assert_eq!(used, work.reading);
    }

    #[test]
    fn an_answer_that_fits_no_task_of_ours_is_garbage() {
        let work = Work::new(Purpose::Probe, job(1), Instant::now());
        let open = r#"{"status":"open","effects":[]}"#.to_owned();
        assert!(work.end(Reply::Ran(vec![open.clone()])).is_ok());
        for reply in [
            Reply::Ran(Vec::new()),
            Reply::Ran(vec![open.clone(), open]),
            // There is no past.
            Reply::Diverged {
                step: 0,
                outcomes: Vec::new(),
            },
            Reply::Loaded(Vec::new()),
        ] {
            assert!(matches!(work.end(reply), Err(Crash::Garbage(_))));
        }
    }

    #[test]
    fn a_task_ends_by_its_time_or_by_its_silence() {
        let now = Instant::now();
        let job = job(1);
        let limit = job.time();
        let work = Work::new(Purpose::Probe, job, now);
        // On Linux a worker that sleeps uses no time.
        assert_eq!(work.next_due(Duration::ZERO, now).unwrap(), now + limit);
        let late = now + SILENCE;
        assert_eq!(work.next_due(limit / 2, late).unwrap(), late + limit / 2);
        assert!(matches!(work.next_due(limit, late), Err(Crash::OverTime)));
        let silent = work.next_due(limit / 2, late + limit);
        assert!(matches!(silent, Err(Crash::Silent)));
    }
}
