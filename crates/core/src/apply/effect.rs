//! What a step asked for, one effect after the other.

use crate::agent::{Agent, Deed, Stage, Waiting};
use crate::boundary::Boundary;
use crate::call::{Wait, WaitOn};
use crate::changes::Changes;
use crate::error::Breach;
use crate::event::{Body, Event, Message, Origin, Outgoing, Queued};
use crate::ids::{AgentId, AgentRef, CallName, Name, RecordNumber, Time};
use crate::key::{Key, Part, Section};
use crate::limits;
use crate::record::{Effect, NewAgent};
use crate::rows::read;
use crate::state;
use crate::task::{Due, Task};

use super::step::Halt;

impl Changes<'_> {
    /// Carries out the effect with this name, and returns what is worth keeping about it.
    pub(super) fn effect(&mut self, name: CallName, effect: Effect) -> Result<Option<Deed>, Halt> {
        let (agent, step) = (name.agent, name.effect.step);
        match effect {
            Effect::Set { name, value } => self.draft_value(agent, name, step, Some(value))?,
            Effect::Delete { name } => self.draft_value(agent, name, step, None)?,
            Effect::Append { list, item } => self.append(agent, list, step, item)?,
            Effect::Cut { list, items } => self.cut(agent, list, step, items)?,

            Effect::Call {
                tag,
                deadline,
                request,
                terms,
            } => {
                let deed = self.wait_for(name, tag, deadline, (WaitOn::Call, 0))?;
                self.call(name, request, terms)?;
                return Ok(Some(deed));
            }
            Effect::Ask {
                tag,
                deadline,
                question,
                room,
            } => {
                let on = (WaitOn::Person(question), room);
                return self.wait_for(name, tag, deadline, on).map(Some);
            }
            Effect::Timer { tag, at } => {
                return self.wait_for(name, tag, at, (WaitOn::Timer, 0)).map(Some);
            }
            Effect::Receive { tag, deadline } => {
                return self.ask_for_message(name, tag, deadline).map(Some);
            }
            Effect::Cancel { tag } => {
                let cancelled = self.cancel(agent, tag)?;
                return Ok(cancelled.map(|wait| Deed::Cancelled { wait }));
            }

            Effect::Send { to, text } => {
                self.send(name, to, text)?;
                return Ok(Some(Deed::Sent { to }));
            }
            Effect::Make(new) => {
                let helper = self.make_helper(agent, new)?;
                return Ok(Some(Deed::Made { helper }));
            }
            Effect::End { id } => return self.end_helper(agent, id),
        }
        Ok(None)
    }

    fn wait_for(
        &mut self,
        name: CallName,
        tag: Name,
        deadline: Time,
        (on, room): (WaitOn, u64),
    ) -> Result<Deed, Halt> {
        let wait = Wait {
            tag: tag.clone(),
            deadline,
            room,
            chain: self.chain(name.agent)?,
            on,
        };
        self.open_wait(name, wait)?;
        Ok(Deed::Waited(Waiting {
            wait: name.effect,
            tag,
        }))
    }

    fn ask_for_message(&mut self, name: CallName, tag: Name, deadline: Time) -> Result<Deed, Halt> {
        let deed = self.wait_for(name, tag, deadline, (WaitOn::Message, 0))?;
        let mut before = None;
        self.update_agent(name.agent, |agent| {
            if let Stage::Open(turn) = &mut agent.stage {
                before = turn.receiving.replace(name.effect);
            }
        })?;
        if before.is_some() {
            return Err(Breach::AlreadyReceiving.into());
        }
        self.receive_from_inbox(name)?;
        Ok(deed)
    }

    fn send(&mut self, name: CallName, to: AgentId, text: Vec<u8>) -> Result<(), Halt> {
        let chain = self.next_chain(name.agent)?;
        let turn = name.effect.turn;
        let birth: Option<RecordNumber> = read(self, &Key::Address(to))?;
        let Some(birth) = birth else {
            let event = Event::Returned { to };
            self.answer_to(name.agent, turn, Queued { chain, event })?;
            return Ok(());
        };
        let body = Body::Text(text);
        let mail = Outgoing { turn, chain, body };
        Ok(self.post(name.agent, AgentRef { id: to, birth }, mail)?)
    }

    fn make_helper(&mut self, maker: AgentRef, new: NewAgent) -> Result<AgentRef, Halt> {
        let chain = self.next_chain(maker)?;
        let head = state::agent(self, maker)?;
        if head.helpers >= limits::HELPERS {
            return Err(Breach::TooManyHelpers.into());
        }
        let is_inside = read::<Boundary>(self, &Key::Boundary(new.boundary, Section::Head))?
            .is_some()
            && state::levels(self, new.boundary)?
                .iter()
                .any(|(level, _)| *level == head.boundary);
        if !is_inside {
            return Err(Breach::OutsideBoundary.into());
        }
        if self.is_taken(new.id)? {
            return Err(Breach::AgentExists.into());
        }
        if !self.has_program(new.boundary, new.code)? {
            return Err(Breach::NoProgram.into());
        }
        if let Some(level) = self.full_of_agents(new.boundary)? {
            return Err(Breach::TooManyAgents(level).into());
        }
        let helper = self.settle_in(&new, Some(maker))?;
        self.write(Key::Agent(maker, Part::Helper(helper)), ())?;
        self.update_agent(maker, |agent: &mut Agent| agent.helpers += 1)?;
        let message = Message {
            from: Origin::Agent(maker),
            body: Body::Text(new.text),
        };
        match self.arrive(helper, chain, message)? {
            Some(level) => Err(Breach::NoRoom(level).into()),
            None => Ok(helper),
        }
    }

    /// Ends a helper or the agent itself, after this record. For any other agent nothing happens, so
    /// that nobody can find out this way who else exists.
    fn end_helper(&mut self, agent: AgentRef, id: AgentId) -> Result<Option<Deed>, Halt> {
        let birth: Option<RecordNumber> = read(self, &Key::Address(id))?;
        let Some(birth) = birth else {
            return Ok(None);
        };
        let helper = AgentRef { id, birth };
        let is_helper = read(self, &Key::Agent(agent, Part::Helper(helper)))? == Some(());
        if helper != agent && !is_helper {
            return Ok(None);
        }
        self.write(Key::Task(Task::Wake(self.now, Due::End(helper))), ())?;
        Ok(Some(Deed::Ended { helper }))
    }

    /// The chain of the open turn, which what it waits for goes on with.
    fn chain(&self, agent: AgentRef) -> Result<u16, Halt> {
        match state::agent(self, agent)?.stage {
            Stage::Open(turn) => Ok(turn.chain),
            Stage::Idle | Stage::Ended => Ok(0),
        }
    }

    /// The chain of a message that the open turn sends.
    fn next_chain(&self, agent: AgentRef) -> Result<u16, Halt> {
        let chain = self.chain(agent)? + 1;
        if chain > limits::CHAIN {
            return Err(Breach::ChainTooLong.into());
        }
        Ok(chain)
    }
}
