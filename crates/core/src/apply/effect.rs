//! What a step asked for, one effect after the other.

use crate::agent::{Deed, Stage, Waiting};
use crate::call::{Wait, WaitOn};
use crate::changes::Changes;
use crate::error::Breach;
use crate::event::{Body, Event, Outgoing, Queued, Recipient};
use crate::ids::{AgentRef, CallName, Name, Time};
use crate::key::{Key, Part};
use crate::limits;
use crate::names::{find_address, find_helper};
use crate::record::Effect;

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

            Effect::Call(new) => return self.make_call(name, new).map(Some),
            Effect::Ask {
                tag,
                deadline,
                question,
                room,
            } => {
                let key = Key::Agent(agent, Part::Question(name.effect));
                self.write(key, question)?;
                let on = (WaitOn::Person, room);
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
                self.send(name, to.clone(), text)?;
                return Ok(Some(Deed::Sent { to }));
            }
            Effect::Make { within, new } => return self.make_helper(agent, &within, new).map(Some),
            Effect::MakeBoundary {
                name: own,
                within,
                limits,
            } => {
                let boundary = self.make_own_boundary(name, own, &within, limits)?;
                return Ok(Some(Deed::MadeBoundary { boundary }));
            }
            Effect::DeleteBoundary { name } => {
                let boundary = self.own_boundary(agent, &name)?;
                self.delete_boundary(boundary, self.now)?;
                return Ok(Some(Deed::DeletedBoundary { boundary }));
            }
            Effect::Lock { within, door, lock } => {
                return self.turn_own_lock(agent, &within, &door, lock).map(Some);
            }
            Effect::Hand { to, tool } => return self.hand_own(agent, &to, &tool).map(Some),
            Effect::TakeBack { from, tool } => {
                return self.take_back_own(agent, &from, &tool).map(Some);
            }
            Effect::End => return self.end_soon(agent).map(Some),
            Effect::EndHelper { name } => {
                let helper = find_helper(self, agent, &name)?;
                return helper.map(|it| self.end_soon(it)).transpose();
            }
        }
        Ok(None)
    }

    pub(super) fn wait_for(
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

    fn send(&mut self, name: CallName, to: Recipient, text: Vec<u8>) -> Result<(), Halt> {
        let chain = self.next_chain(name.agent)?;
        let turn = name.effect.turn;
        let receiver = match &to {
            Recipient::Agent(id) => find_address(self, *id)?,
            Recipient::Helper(helper) => find_helper(self, name.agent, helper)?,
        };
        let Some(receiver) = receiver else {
            let event = Event::Returned { to };
            self.answer_to(name.agent, turn, Queued { chain, event })?;
            return Ok(());
        };
        let body = Body::Text(text);
        let sent = self.now;
        let mail = Outgoing {
            turn,
            sent,
            chain,
            to,
            body,
        };
        Ok(self.post(name.agent, receiver, mail)?)
    }

    /// Ends an agent after this record.
    fn end_soon(&mut self, agent: AgentRef) -> Result<Deed, Halt> {
        self.write(Key::Task(Task::Wake(self.now, Due::End(agent))), ())?;
        Ok(Deed::Ended { agent })
    }

    /// The chain of the open turn, which what it waits for goes on with.
    fn chain(&self, agent: AgentRef) -> Result<u16, Halt> {
        match state::agent(self, agent)?.stage {
            Stage::Open(turn) => Ok(turn.chain),
            Stage::Idle | Stage::Ended => Ok(0),
        }
    }

    /// The chain of a message that the open turn sends.
    pub(super) fn next_chain(&self, agent: AgentRef) -> Result<u16, Halt> {
        let chain = self.chain(agent)? + 1;
        if chain > limits::CHAIN {
            return Err(Breach::ChainTooLong.into());
        }
        Ok(chain)
    }
}
