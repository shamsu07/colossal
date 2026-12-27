//! What comes from outside, each request accepted once.

use crate::agent::Held;
use crate::boundary::{Boundary, Privacy};
use crate::call::{CallState, Evidence};
use crate::changes::Changes;
use crate::command::{AgentChange, BoundaryChange, Command, Request};
use crate::error::{Refusal, Result};
use crate::event::Origin;
use crate::ids::{AgentRef, Attempt, BoundaryId, Caller, Place};
use crate::key::{Key, Section};
use crate::limits;
use crate::people::check_right;
use crate::program::ProgramRef;
use crate::receipt::{Fate, Receipt};
use crate::rows::read;
use crate::state;

use super::door::NotInside;

impl Changes<'_> {
    pub(super) fn outside(&mut self, request: Request, command: Command) -> Result<()> {
        self.check_new(request)?;
        check_right(self, request.caller, &command, self.now)?;
        let has_reply = matches!(command, Command::MakeAgent { .. } | Command::Message { .. });
        self.obey(request, command)?;
        let fate = if has_reply { Fate::Waiting } else { Fate::Done };
        Ok(self.remember(request, fate)?)
    }

    fn obey(&mut self, request: Request, command: Command) -> Result<()> {
        let origin = Origin::Outside(request.caller, request.id);
        match command {
            Command::Begin {
                hash_key,
                limits,
                name,
                key,
            } => self.begin(hash_key, limits, name, key)?,
            Command::MakeBoundary {
                parent,
                name,
                limits,
            } => self.make_boundary(parent, name, limits)?,
            Command::Boundary { id, change } => self.change_boundary(request.caller, id, change)?,
            Command::PutProgram {
                boundary,
                name,
                build,
                text,
            } => self.put_program(&ProgramRef { boundary, name }, build, text)?,
            Command::UseVersion {
                boundary,
                name,
                code,
            } => self.use_version(&ProgramRef { boundary, name }, code)?,
            Command::TakeProgram {
                boundary,
                name,
                code,
            } => self.take_program(boundary, name, code)?,
            Command::RemoveProgram { boundary, name } => {
                self.remove_program(&ProgramRef { boundary, name })?;
            }
            Command::PutTool {
                boundary,
                name,
                tool,
            } => self.put_tool(request.caller, boundary, &name, tool)?,
            Command::RemoveTool { boundary, name } => self.remove_tool(boundary, &name)?,
            Command::AddPerson { boundary, person } => {
                self.add_person(request.caller, boundary, person)?;
            }
            Command::RemovePerson { person } => self.remove_person(request.caller, person)?,
            Command::Look { boundary } => self.look(request.caller, boundary)?,
            Command::MakeAgent { boundary, new } => self.make_agent(origin, boundary, new)?,
            Command::Agent { agent, change } => self.change_agent(agent, change)?,
            Command::Message {
                boundary,
                name,
                text,
                otherwise_make,
            } => self.message(origin, (boundary, &name), text, otherwise_make)?,
            Command::Answer { question, text } => self.answer(question, text)?,
            Command::Decide(decision) => self.decide(decision)?,
            Command::Settle { attempt, evidence } => self.settle_unknown(attempt, evidence)?,
        }
        Ok(())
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

    fn change_boundary(
        &mut self,
        caller: Caller,
        id: BoundaryId,
        change: BoundaryChange,
    ) -> Result<()> {
        self.boundary(id)?;
        match change {
            BoundaryChange::Limit(limits) => {
                let key = Key::Boundary(id, Section::Head);
                Ok(self.update(key, |boundary: &mut Boundary| {
                    boundary.budget.limit(limits);
                })?)
            }
            BoundaryChange::Pause => self.pause_boundary(id),
            BoundaryChange::Resume => self.resume_boundary(id),
            BoundaryChange::Delete if id == BoundaryId::OUTERMOST => {
                Err(Refusal::WrongState.into())
            }
            BoundaryChange::Delete => Ok(self.delete_boundary(id, self.now)?),
            BoundaryChange::Lock { door, lock } => {
                let at = Place::Boundary(id);
                let before = self.usage(at)?;
                let turned = self.turn_lock(at, door, lock)?;
                turned.map_err(|NotInside| Refusal::NotInside)?;
                match self.overgrown(at, &before)? {
                    Some(level) => Err(Refusal::NoRoom(level).into()),
                    None => Ok(()),
                }
            }
            BoundaryChange::Hand(tool) => Ok(self.hand(id, &tool)??),
            BoundaryChange::TakeBack(tool) => Ok(self.take_back(id, &tool)??),
            BoundaryChange::OwnTools(lock) => {
                let key = Key::Boundary(id, Section::Head);
                Ok(self.update(key, |boundary: &mut Boundary| boundary.own_tools = lock)?)
            }
            BoundaryChange::Accept { tool, line } => self.accept(id, &tool, line),
            BoundaryChange::Entrust(people) => self.entrust(id, people),
            BoundaryChange::Show => self.turn_privacy(id, Privacy::Private, Privacy::Shown),
            BoundaryChange::Hide => self.turn_privacy(id, Privacy::Shown, Privacy::Private),
            BoundaryChange::PutToolKey { name, sealed } => {
                self.put_tool_key(caller, id, &name, sealed)
            }
            BoundaryChange::RemoveToolKey(name) => self.remove_tool_key(id, &name),
        }
    }

    fn change_agent(&mut self, agent: AgentRef, change: AgentChange) -> Result<()> {
        let head = state::living(self, agent)?;
        match change {
            AgentChange::Program(name) => self.change_program(agent, &name)?,
            AgentChange::Limit(limits) => {
                self.update_agent(agent, |agent| agent.budget.limit(limits))?;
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
            | CallState::Asking
            | CallState::Ready { .. }
            | CallState::Sent { .. }
            | CallState::Claimed { .. } => Err(Refusal::WrongState.into()),
        }
    }
}
