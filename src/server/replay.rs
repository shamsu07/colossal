//! Runs the steps of a machine that doesn't run again and compares what they come to with its log
//! (`kernel.md`, 3.3). Each is given what it was given then, so all answers come from the log, and
//! nothing goes out.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use colossal_core::{
    Agent, Entry, Key, Next, Part, Record, RecordNumber, Rows, Run, Step, StepResult, next_run,
};
use colossal_node::{Ran, go_through, last_record};
use colossal_steps::{Done, Steps};
use rustix::event::{self, Timespec};
use rustix::io::Errno;

use super::Result;
use super::watch::{Moment, moment, read};
use super::workers::{Workers, open_steps};

/// What to run again.
#[derive(Clone, Copy, Debug)]
pub struct Wish<'a> {
    /// Only the steps of agents with this name.
    pub agent: Option<&'a str>,
    /// Ends the replay with an error once it is true.
    pub stop: &'a AtomicBool,
}

/// What came of running a machine's steps again.
#[derive(Debug, Default)]
pub struct Replay {
    pub records: u64,
    /// How many steps came to the same as before.
    pub same: u64,
    /// How many didn't. The first of them were told.
    pub different: u64,
    pub unchecked: BTreeMap<Unchecked, u64>,
    /// The first record that the history lacks, if it has a hole. Nothing after it was looked at.
    pub missing: Option<RecordNumber>,
}

/// Why a step wasn't run again.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unchecked {
    /// Its agent was held, paused or further on by the time it was saved, so nothing came of it.
    Refused,
    /// Its version of the program isn't there any more.
    Gone,
    /// This computer couldn't, for this reason.
    Failed(String),
}

/// What is told while a replay runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told {
    /// It has come to this record, and the last is that one.
    Reached {
        record: RecordNumber,
        last: RecordNumber,
    },
    Differs(Difference),
}

/// A step that comes to something else than it did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    pub record: RecordNumber,
    pub at: Moment,
    pub program: String,
    pub version: u64,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    Result {
        then: StepResult,
        now: StepResult,
    },
    /// Nothing that counts, but a hash of what the program said tells that it isn't the same.
    Hash,
    /// It had a result, and has none now, for this reason.
    Nothing(String),
}

enum Check {
    Same,
    Different(What),
    Unchecked(Unchecked),
}

struct Replayer<'a, T> {
    steps: Steps,
    wish: Wish<'a>,
    last: RecordNumber,
    tell: T,
    found: Replay,
}

/// Runs the steps in the history of the machine in `directory` again. The caller has made sure that the
/// machine doesn't run, and nothing of it is changed. The empty folder `scratch` is for the state, the
/// engine and the starts of programs.
pub fn replay(
    directory: &Path,
    scratch: &Path,
    workers: Workers,
    wish: Wish<'_>,
    tell: impl FnMut(Told),
) -> Result<Replay> {
    let mut replayer = Replayer {
        steps: open_steps(scratch, workers)?,
        wish,
        last: last_record(directory)?,
        tell,
        found: Replay::default(),
    };
    let missing = go_through(directory, scratch, |rows, entry| {
        Ok(replayer.look(rows, entry)?)
    })?;
    Ok(Replay {
        missing,
        ..replayer.found
    })
}

impl<T: FnMut(Told)> Replayer<'_, T> {
    fn look(&mut self, rows: &dyn Rows, entry: &Entry) -> io::Result<()> {
        self.go_on()?;
        self.found.records += 1;
        (self.tell)(Told::Reached {
            record: entry.number,
            last: self.last,
        });
        let Record::Step(step) = &entry.record else {
            return Ok(());
        };
        let head = read::<Agent>(rows, &Key::Agent(step.agent, Part::Head))?;
        let name = head.as_ref().map(|head| &*head.name.0);
        if self.wish.agent.is_some() && self.wish.agent != name {
            return Ok(());
        }
        match self.check(rows, step)? {
            Check::Same => self.found.same += 1,
            Check::Unchecked(why) => *self.found.unchecked.entry(why).or_default() += 1,
            Check::Different(what) => {
                self.found.different += 1;
                let at = moment(rows, step.agent, (step.turn.0, step.step.0))?;
                if let (Some(head), Some(at)) = (head, at) {
                    (self.tell)(Told::Differs(Difference {
                        record: entry.number,
                        at,
                        program: head.program.name.0,
                        version: step.given.code.0,
                        what,
                    }));
                }
            }
        }
        Ok(())
    }

    fn check(&mut self, rows: &dyn Rows, step: &Step) -> io::Result<Check> {
        let run = match given(rows, step)? {
            Ok(run) => run,
            Err(why) => return Ok(Check::Unchecked(why)),
        };
        Ok(match self.run(rows, &run)? {
            Some(done) => compare(step, done),
            None => Check::Unchecked(Unchecked::Gone),
        })
    }

    /// None if the program is gone.
    fn run(&mut self, rows: &dyn Rows, run: &Run) -> io::Result<Option<Done>> {
        if self.steps.start(rows, run)?.is_none() {
            return Ok(None);
        }
        loop {
            while let Some(chore) = self.steps.take_chore() {
                self.steps.did(chore.run());
            }
            self.steps.pump(rows)?;
            // Whoever ends this in a terminal ends the workers too, which says nothing about the step.
            self.go_on()?;
            if self.steps.is_sick() {
                return Err(io::Error::other(
                    "on this computer, workers fail even at a program of our own",
                ));
            }
            if let Some(done) = self.steps.take_done().pop() {
                return Ok(Some(done));
            }
            self.wait()?;
        }
    }

    fn go_on(&self) -> io::Result<()> {
        if self.wish.stop.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    fn wait(&self) -> io::Result<()> {
        let left = self.steps.due().saturating_duration_since(Instant::now());
        let left = Timespec::try_from(left).map_err(io::Error::other)?;
        let mut fds: Vec<_> = self.steps.poll_fds().collect();
        match event::poll(&mut fds, Some(&left)) {
            Ok(_) | Err(Errno::INTR) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

/// What the step was given. The state has to be the one that its record found.
fn given(rows: &dyn Rows, step: &Step) -> io::Result<Result<Run, Unchecked>> {
    let next = match next_run(rows, step.agent, step.given.time, step.given.seed) {
        Ok(next) => next,
        Err(colossal_core::Error::Refused(_)) => return Ok(Err(Unchecked::Refused)),
        Err(colossal_core::Error::Rows(error)) => return Err(error),
    };
    let mut run = match next {
        Next::Step(run) => run,
        Next::Nothing => return Ok(Err(Unchecked::Refused)),
        Next::Outdated(..) => return Ok(Err(Unchecked::Gone)),
    };
    let next = &mut run.next;
    let events = usize::try_from(step.events).unwrap_or(usize::MAX);
    let is_next = (next.turn, next.step) == (step.turn, step.step);
    if !is_next || next.given.code != step.given.code || next.events.len() < events {
        return Ok(Err(Unchecked::Refused));
    }
    // More may have come while it ran, and others have spent some of what was left.
    next.events.truncate(events);
    next.given = step.given.clone();
    Ok(Ok(run))
}

fn compare(step: &Step, done: Done) -> Check {
    let trouble = done.log.trouble.unwrap_or_default();
    match done.ran {
        Ran::Step { result, .. } if result != step.result => Check::Different(What::Result {
            then: step.result.clone(),
            now: result,
        }),
        Ran::Step { digest, events, .. } if (digest, events) != (step.digest, step.events) => {
            Check::Different(What::Hash)
        }
        Ran::Step { .. } => Check::Same,
        Ran::Crashed | Ran::NotLoaded | Ran::Diverged { .. } => {
            Check::Different(What::Nothing(trouble))
        }
        Ran::NotRun => Check::Unchecked(Unchecked::Failed(trouble)),
    }
}

#[cfg(test)]
mod tests;
