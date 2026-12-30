//! When agents take their next steps, by the limits on steps a second (`kernel.md`, 3.6).
//!
//! An agent that has something to do asks the levels around it for a time, itself first. It asks the
//! next one only when that time has come, so a crowd that waits at one level takes nothing from
//! those outside of it. And it asks again after each step, so a loop gets its next time after all
//! those who asked meanwhile.

use std::io;
use std::mem;
use std::sync::Arc;

use crate::agent::{Agent, When};
use crate::budget::Limits;
use crate::changes::Changes;
use crate::ids::{AgentRef, Place};
use crate::key::{Key, Part};
use crate::rows::{Rows, read};
use crate::state;
use crate::task::{Due, Task};
use crate::tree;

impl Changes<'_> {
    /// Sees to it that those agents have a time for their next step that have something to do, and
    /// only those. It looks at the agents that changed since the last time.
    pub(super) fn plan_steps(&mut self) -> io::Result<()> {
        for agent in mem::take(&mut self.changed) {
            let head: Option<Arc<Agent>> = read(self, &Key::Agent(agent, Part::Head))?;
            let Some(head) = head else { continue };
            match (head.has_work(), head.next) {
                (true, None) => self.ask_levels(agent, 0)?,
                (true, Some(When::Now)) => self.write(Key::Task(Task::Step(agent)), ())?,
                (false, Some(_)) => self.use_time(agent)?,
                (true, Some(When::Later { .. })) | (false, None) => {}
            }
        }
        Ok(())
    }

    /// The agent's next step needs another time, because this one is used or isn't needed.
    pub(super) fn use_time(&mut self, agent: AgentRef) -> io::Result<()> {
        if let Some(next) = state::agent(self, agent)?.next {
            self.delete(&Key::Task(task(agent, next)))?;
            self.update_agent(agent, |agent| agent.next = None)?;
        }
        Ok(())
    }

    /// The time has come that one level gave to the agent's next step.
    pub(super) fn ask_on(&mut self, agent: AgentRef) -> io::Result<()> {
        match state::agent(self, agent)?.next {
            Some(When::Later { passed, .. }) => self.ask_levels(agent, passed + 1),
            Some(When::Now) | None => Ok(()),
        }
    }

    /// Asks all levels but for so many of the innermost ones, until one has no time for now.
    fn ask_levels(&mut self, agent: AgentRef, passed: usize) -> io::Result<()> {
        let mut next = When::Now;
        let levels = tree::levels(self, Place::Agent(agent))?;
        for (passed, (level, mut head)) in levels.into_iter().enumerate().skip(passed) {
            let budget = head.budget_mut();
            if budget.limits.steps == Limits::NONE.steps {
                continue;
            }
            let time = budget.pace.next(budget.limits.steps, self.now);
            self.write(level.head(), head)?;
            if time > self.now {
                next = When::Later { time, passed };
                break;
            }
        }
        self.write(Key::Task(task(agent, next)), ())?;
        self.update_agent(agent, |agent| agent.next = Some(next))
    }
}

fn task(agent: AgentRef, next: When) -> Task {
    match next {
        When::Now => Task::Step(agent),
        When::Later { time, .. } => Task::Wake(time, Due::Step(agent)),
    }
}
