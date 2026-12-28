//! Agents' steps, one at a time for each agent.
//!
//! ```text
//!   sleeps --task--> Ready --job taken--> Running --ran--> Reported --applied--> sleeps, or Ready
//!                      ^                   |    |
//!                      +------ Paused <----+    +--> sleeps, or Ready, if a person ended the turn
//!                                   not run
//! ```

use std::io;

use colossal_core::{
    AgentRef, Build, CodeVersion, Error, Given, Input, Next, Record, Rows, Seed, Step, StepNumber,
    StuckCause, Time, TurnNumber, find_version, next_run,
};

use super::Work;
use crate::action::{Action, Job, JobId, Ran};
use crate::rows;

/// How many ticks pass before a job that no worker could take comes again.
const PAUSE: u64 = 10;

/// How many agents that have nothing to do any more are passed over at once. When a boundary is
/// paused, any number of them may be ready.
const PASSED_OVER: usize = 100;

/// Where the next step of an agent is.
#[derive(Debug)]
pub(super) enum Stepping {
    Ready,
    Paused,
    Running(Running),
    /// A record says what came of it, and isn't applied yet.
    Reported,
}

/// What a step's record needs of its job.
#[derive(Debug)]
pub(super) struct Running {
    job: JobId,
    turn: TurnNumber,
    step: StepNumber,
    given: Given,
    /// How many events it had.
    events: usize,
}

impl Stepping {
    pub(super) fn job(&self) -> Option<JobId> {
        match self {
            Self::Running(running) => Some(running.job),
            Self::Ready | Self::Paused | Self::Reported => None,
        }
    }
}

impl Work {
    /// The agent has a step to do. If one is under way, it is looked at again after that.
    pub(super) fn step(&mut self, agent: AgentRef) {
        self.steps.entry(agent).or_insert_with(|| {
            self.ready.push(agent);
            Stepping::Ready
        });
    }

    /// The next step for a worker, of the agent whose turn it is.
    pub(crate) fn take_job(
        &mut self,
        rows: &dyn Rows,
        now: Time,
        mut seed: impl FnMut() -> Seed,
    ) -> io::Result<Option<Job>> {
        self.gave_up = false;
        for _ in 0..PASSED_OVER {
            let Some(agent) = self.ready.pop() else {
                return Ok(None);
            };
            let run = match next_run(rows, agent, now, seed()) {
                Ok(Next::Step(run)) => run,
                Ok(Next::Outdated(turn, step)) => {
                    self.ready.end(agent);
                    self.steps.insert(agent, Stepping::Reported);
                    self.records.push(Record::Stuck {
                        agent,
                        turn,
                        step,
                        cause: StuckCause::Outdated,
                    });
                    continue;
                }
                // Its events may be gone since, or the agent itself.
                Ok(Next::Nothing) | Err(Error::Refused(_)) => {
                    self.ready.end(agent);
                    self.steps.remove(&agent);
                    continue;
                }
                Err(Error::Rows(error)) => return Err(error),
            };
            self.jobs += 1;
            let id = JobId {
                agent,
                term: self.term,
                number: self.jobs,
            };
            let Input {
                turn,
                step,
                given,
                events,
                ..
            } = &run.next;
            let running = Running {
                job: id,
                turn: *turn,
                step: *step,
                given: given.clone(),
                events: events.len(),
            };
            self.steps.insert(agent, Stepping::Running(running));
            return Ok(Some(Job { id, run }));
        }
        self.gave_up = true;
        Ok(None)
    }

    /// Takes in what came of a job, unless it was forgotten.
    pub(crate) fn ran(
        &mut self,
        rows: &dyn Rows,
        job: JobId,
        ran: Ran,
        tick: u64,
    ) -> io::Result<()> {
        let agent = job.agent;
        let Some(Stepping::Running(running)) = self.steps.get(&agent) else {
            return Ok(());
        };
        if running.job != job {
            return Ok(());
        }
        self.ready.end(agent);
        let given = running.given.clone();
        let (turn, step) = (running.turn, running.step);
        let stuck = |cause| Record::Stuck {
            agent,
            turn,
            step,
            cause,
        };
        let had =
            |events| usize::try_from(events).is_ok_and(|it| (1..=running.events).contains(&it));
        let record = match ran {
            // It may be about an event that came since, which nobody has seen.
            Ran::Step { events, .. } if !had(events) => stuck(StuckCause::Crashed),
            Ran::Step {
                events,
                ran,
                digest,
                result,
                build,
            } => {
                self.built(rows, agent, given.code, build)?;
                Record::Step(Step {
                    agent,
                    turn,
                    step,
                    given,
                    events,
                    ran,
                    digest,
                    result,
                })
            }
            Ran::Crashed => stuck(StuckCause::Crashed),
            Ran::NotLoaded => stuck(StuckCause::NotLoaded),
            Ran::Diverged { build } => {
                self.built(rows, agent, given.code, build)?;
                stuck(StuckCause::Diverged)
            }
            Ran::NotRun => {
                self.steps.insert(agent, Stepping::Paused);
                self.paused.push_back((tick + PAUSE, agent));
                return Ok(());
            }
        };
        self.steps.insert(agent, Stepping::Reported);
        self.records.push(record);
        Ok(())
    }

    /// Has the log say with what this version of the agent's program begins now, if that is
    /// something else than before. It has to come before the record of what ran.
    fn built(
        &mut self,
        rows: &dyn Rows,
        agent: AgentRef,
        code: CodeVersion,
        build: Build,
    ) -> io::Result<()> {
        // Without them the record of what ran is refused too.
        let Some(head) = rows::head(rows, agent)? else {
            return Ok(());
        };
        let Some((boundary, version)) = find_version(rows, head.boundary, code)? else {
            return Ok(());
        };
        let last = self.builds.get(&code).unwrap_or(&version.build);
        if *last != build {
            self.builds.insert(code, build);
            self.records.push(Record::Rebuild {
                boundary,
                code,
                build,
            });
        }
        Ok(())
    }

    /// Ends the pauses that are over by this tick.
    pub(crate) fn tick(&mut self, tick: u64) {
        while let Some((_, agent)) = self.paused.pop_front_if(|(end, _)| *end <= tick) {
            self.steps.insert(agent, Stepping::Ready);
            self.ready.push(agent);
        }
    }

    /// The record of the agent's job is applied. If it was refused, there may be another step to do
    /// than the one that ran.
    pub(super) fn reported(&mut self, rows: &dyn Rows, agent: AgentRef) -> io::Result<()> {
        if let Some(Stepping::Reported) = self.steps.get(&agent) {
            self.look_again(rows, agent)?;
        }
        Ok(())
    }

    /// Forgets the agent's job if its step is no longer the next one.
    pub(super) fn interrupted(&mut self, rows: &dyn Rows, agent: AgentRef) -> io::Result<()> {
        let Some(Stepping::Running(running)) = self.steps.get(&agent) else {
            return Ok(());
        };
        let head = rows::head(rows, agent)?;
        let is_next = |running: &Running| {
            head.is_some_and(|head| {
                head.is_ready() && head.next_step() == (running.turn, running.step)
            })
        };
        if !is_next(running) {
            self.actions.push(Action::Forget(running.job));
            self.ready.end(agent);
            self.look_again(rows, agent)?;
        }
        Ok(())
    }

    fn look_again(&mut self, rows: &dyn Rows, agent: AgentRef) -> io::Result<()> {
        self.steps.remove(&agent);
        if rows::head(rows, agent)?.is_some_and(|head| head.is_ready()) {
            self.step(agent);
        }
        Ok(())
    }
}
