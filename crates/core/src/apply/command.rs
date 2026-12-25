//! What comes from outside, each request accepted once.

use crate::agent::Held;
use crate::boundary::Boundary;
use crate::call::{CallState, Evidence};
use crate::changes::Changes;
use crate::command::{AgentChange, Command, Request};
use crate::error::{Refusal, Result};
use crate::event::Origin;
use crate::ids::{AgentRef, Attempt};
use crate::key::{Key, Section};
use crate::limits;
use crate::receipt::{Fate, Receipt};
use crate::rows::read;
use crate::state;

impl Changes<'_> {
    pub(super) fn outside(&mut self, request: Request, command: Command) -> Result<()> {
        self.check_new(request)?;
        let origin = Origin::Outside(request.caller, request.id);
        let mut fate = Fate::Done;
        match command {
            Command::MakeBoundary { id, parent, limits } => {
                self.make_boundary(id, Boundary::new(parent, limits))?;
            }
            Command::SetLimits { id, limits } => {
                self.boundary(id)?;
                self.update(
                    Key::Boundary(id, Section::Head),
                    |boundary: &mut Boundary| {
                        boundary.limits = limits;
                    },
                )?;
            }
            Command::AddProgram {
                boundary,
                start,
                text,
            } => self.add_program(boundary, start, text)?,
            Command::RemoveProgram { boundary, code } => self.remove_program(boundary, code)?,
            Command::PutTool {
                boundary,
                name,
                tool,
            } => self.put_tool(boundary, name, tool)?,
            Command::RemoveTool { boundary, name } => self.remove_tool(boundary, name)?,
            Command::MakeAgent(new) => {
                self.make_agent(origin, new)?;
                fate = Fate::Waiting;
            }
            Command::Agent { agent, change } => self.change_agent(agent, change)?,
            Command::Message { to, text } => {
                self.message(origin, to, text)?;
                fate = Fate::Waiting;
            }
            Command::Answer { question, text } => self.answer(question, text)?,
            Command::Settle { attempt, evidence } => self.settle_unknown(attempt, evidence)?,
        }
        Ok(self.remember(request, fate)?)
    }

    /// Whether the request is of now and wasn't accepted before.
    fn check_new(&self, request: Request) -> Result<()> {
        let made = request.id.made;
        if made.after(limits::REQUEST) <= self.now || made > self.now.after(limits::REQUEST) {
            return Err(Refusal::RequestExpired.into());
        }
        let receipt: Option<Receipt> = read(self, &Key::Request(request.caller, request.id))?;
        match receipt {
            None => Ok(()),
            Some(receipt) if receipt.digest == request.digest => {
                Err(Refusal::Repeated(receipt.record).into())
            }
            Some(_) => Err(Refusal::RequestReused.into()),
        }
    }

    fn change_agent(&mut self, agent: AgentRef, change: AgentChange) -> Result<()> {
        let head = state::living(self, agent)?;
        match change {
            AgentChange::Upgrade(code) => {
                if !self.has_program(head.boundary, code)? {
                    return Err(Refusal::NoProgram.into());
                }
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
