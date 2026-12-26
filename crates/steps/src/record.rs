//! What a program asked for, as the core's record has it.
//!
//! A worker may be taken over, so none of its words is a reason to do anything: the core checks what
//! an agent may do, and what is of no use to the core fails the turn here.

use std::io;

use colossal_core::{
    AgentRef, BoundaryId, Effect, Limits, Name, NewAgent, Rows, Setup, StepResult, Within, limits,
};
use colossal_gateway::Prices;
use colossal_worker::{Asked, Helper, Outcome, Status};

use crate::names;

mod call;
#[cfg(test)]
mod tests;

/// Who asks, in which state.
pub(crate) struct Asking<'a> {
    pub(crate) rows: &'a dyn Rows,
    pub(crate) agent: AgentRef,
    /// Where the agent lives.
    pub(crate) boundary: BoundaryId,
    /// What the agent runs.
    pub(crate) program: &'a Name,
    pub(crate) prices: &'a Prices,
}

/// Why nothing comes of what a program asked for.
enum Halt {
    /// The state can't be read.
    Rows(io::Error),
    /// The turn fails, with these words for the program's author.
    Turn(String),
}

impl From<io::Error> for Halt {
    fn from(error: io::Error) -> Self {
        Self::Rows(error)
    }
}

impl Asking<'_> {
    pub(crate) fn result(&self, outcome: Outcome) -> io::Result<StepResult> {
        let result = match outcome.status {
            Status::Failed(reason) => return Ok(failed(reason)),
            Status::Open => self.effects(outcome.asked).map(StepResult::Open),
            Status::Done(reply) => self.effects(outcome.asked).map(|effects| {
                let reply = reply.unwrap_or_default().into_bytes();
                StepResult::Done { effects, reply }
            }),
        };
        match result {
            Err(Halt::Turn(reason)) => Ok(failed(reason)),
            Err(Halt::Rows(error)) => Err(error),
            Ok(result) => Ok(result),
        }
    }

    fn effects(&self, asked: Vec<Asked>) -> Result<Vec<Effect>, Halt> {
        asked.into_iter().map(|asked| self.effect(asked)).collect()
    }

    fn effect(&self, asked: Asked) -> Result<Effect, Halt> {
        Ok(match asked {
            Asked::Effect(effect) => effect,
            Asked::Call { tag, request, less } => Effect::Call(self.call(tag, request, less)?),
            Asked::Send { to, text } => {
                let to = names::agent(self.rows, self.agent, &to)?;
                Effect::Send { to, text }
            }
            Asked::Make(helper) => self.make(helper),
            Asked::End { name: None } => Effect::End,
            Asked::End { name: Some(name) } => Effect::EndHelper { name: Name(name) },
        })
    }

    fn make(&self, helper: Helper) -> Effect {
        let within = match helper.within {
            None => Within::Itself,
            Some(name) => Within::Boundary(Name(name)),
        };
        let setup = Setup {
            program: helper.program.map_or_else(|| self.program.clone(), Name),
            // Those of its maker hold for it, too.
            limits: Limits::NONE,
        };
        let new = NewAgent {
            name: Name(helper.name),
            setup,
            text: helper.text,
        };
        Effect::Make { within, new }
    }
}

/// The core keeps no more of a reason, so no more goes into the log.
fn failed(mut reason: String) -> StepResult {
    reason.truncate(reason.floor_char_boundary(limits::REASON));
    StepResult::Failed(reason)
}
