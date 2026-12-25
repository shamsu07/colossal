//! What a program asked for, as the core's record has it.
//!
//! A worker may be taken over, so none of its words is a reason to do anything: the core checks what
//! an agent may do, and what is of no use to the core fails the turn here.

use std::io;

use colossal_core::{
    AgentRef, BoundaryId, CodeVersion, Effect, NewAgent, Rows, StepResult, limits,
};
use colossal_gateway::Prices;
use colossal_worker::{Asked, Helper, Outcome, Status};

use crate::names;

mod call;
#[cfg(test)]
mod tests;

/// Who asks, in which state.
#[expect(missing_debug_implementations, reason = "it is all of the state")]
pub struct Asking<'a> {
    pub rows: &'a dyn Rows,
    pub agent: AgentRef,
    /// Where the agent lives.
    pub boundary: BoundaryId,
    /// The program that runs.
    pub code: CodeVersion,
    pub prices: &'a Prices,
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
    pub fn result(&self, outcome: Outcome) -> io::Result<StepResult> {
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
                let to = names::agent(self.agent, &to);
                Effect::Send { to, text }
            }
            Asked::Make(helper) => Effect::Make(self.helper(helper)?),
            Asked::End { name } => Effect::End {
                id: name.map_or(self.agent.id, |name| names::helper(self.agent, &name)),
            },
        })
    }

    fn helper(&self, helper: Helper) -> Result<NewAgent, Halt> {
        if helper.within.is_some() {
            let why = "a helper can't live in a boundary of its own yet";
            return Err(Halt::Turn(why.to_owned()));
        }
        let code = match helper.program {
            None => self.code,
            Some(name) => names::program(&name)
                .ok_or_else(|| Halt::Turn(format!("there is no program {name:?}")))?,
        };
        Ok(NewAgent {
            id: names::helper(self.agent, &helper.name),
            boundary: self.boundary,
            code,
            text: helper.text,
        })
    }
}

/// The core keeps no more of a reason, so no more goes into the log.
fn failed(mut reason: String) -> StepResult {
    reason.truncate(reason.floor_char_boundary(limits::REASON));
    StepResult::Failed(reason)
}
