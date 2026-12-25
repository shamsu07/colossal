//! What comes from outside, each request accepted once.

use crate::agent::Held;
use crate::ask::{AgentChange, Ask, Request};
use crate::boundary::Boundary;
use crate::call::{CallState, Evidence};
use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::ids::{AgentRef, Attempt};
use crate::limits;
use crate::rows::{Key, Receipt, read};
use crate::state;
use crate::task::{Due, Task};

impl Changes<'_> {
    pub(super) fn outside(&mut self, request: Request, ask: Ask) -> Result<()> {
        self.accept(request)?;
        match ask {
            Ask::MakeBoundary { id, parent, limits } => {
                self.make_boundary(id, Boundary::new(parent, limits))
            }
            Ask::SetLimits { id, limits } => {
                self.boundary(id)?;
                self.update(Key::Boundary(id), |boundary: &mut Boundary| {
                    boundary.limits = limits;
                })?;
                Ok(())
            }
            Ask::MakeAgent(new) => self.make_agent(request.caller, new),
            Ask::Agent { agent, change } => self.change_agent(agent, change),
            Ask::Message { to, text } => self.message(request.caller, to, text),
            Ask::Answer { question, text } => self.answer(question, text),
            Ask::Settle { attempt, evidence } => self.settle_unknown(attempt, evidence),
        }
    }

    /// Remembers the request until it is too old to be accepted.
    fn accept(&mut self, request: Request) -> Result<()> {
        let expires = request.id.made.after(limits::REQUEST);
        if expires <= self.now || request.id.made > self.now.after(limits::REQUEST) {
            return Err(Refusal::RequestExpired.into());
        }
        let key = Key::Request(request.caller, request.id);
        if let Some(receipt) = read::<Receipt>(self, &key)? {
            return Err(if receipt.digest == request.digest {
                Refusal::Repeated(receipt.record).into()
            } else {
                Refusal::RequestReused.into()
            });
        }
        let receipt = Receipt {
            record: self.number,
            digest: request.digest,
        };
        self.write(key, receipt)?;
        let forget = Due::Forget(request.caller, request.id);
        Ok(self.write(Key::Task(Task::Wake(expires, forget)), ())?)
    }

    fn change_agent(&mut self, agent: AgentRef, change: AgentChange) -> Result<()> {
        let head = state::living(self, agent)?;
        match change {
            AgentChange::Upgrade(code) => {
                self.update_agent(agent, |agent| agent.code = code)?;
            }
            AgentChange::End => self.end(agent)?,
            AgentChange::Hold => self.hold(agent, Held::ByPerson)?,
            AgentChange::Resume => self.resume(agent)?,
            AgentChange::EndTurn(turn) => self.end_turn(agent, &head, turn)?,
        }
        Ok(())
    }

    /// People only know about calls that nobody else can tell anything about.
    fn settle_unknown(&mut self, attempt: Attempt, evidence: Evidence) -> Result<()> {
        match self.last_attempt(attempt)?.state {
            CallState::Unknown { .. } => self.settle(attempt, evidence),
            CallState::Paused { .. }
            | CallState::Ready { .. }
            | CallState::Sent { .. }
            | CallState::Claimed { .. } => Err(Refusal::WrongState.into()),
        }
    }
}
