//! Waits: opened once, and ended once by whatever comes first.
//!
//! A wait is open for as long as its row is there. Everything that ends one takes the row away and
//! brings the one event, so a second end finds nothing to end.

use std::io;

use crate::agent::{Agent, Stage};
use crate::call::{Call, CallState, Wait, WaitOn};
use crate::changes::Changes;
use crate::error::{Breach, Refusal, Result};
use crate::event::{Event, Message, Outcome, Queued, length};
use crate::ids::{AgentRef, CallName, EffectId, Name, Place};
use crate::key::{Key, Part};
use crate::limits;
use crate::rows::{Rows, read, read_known};
use crate::state;
use crate::task::{Due, Task};

use super::step::Halt;

impl Changes<'_> {
    pub(super) fn open_wait(&mut self, name: CallName, wait: Wait) -> Result<(), Halt> {
        let head = state::agent(self, name.agent)?;
        if head.waits >= limits::WAITS {
            return Err(Breach::TooManyWaits.into());
        }
        if head.owed + wait.room > limits::OWED {
            return Err(Breach::NoRoom(Place::Agent(name.agent)).into());
        }
        let room = wait.room;
        self.update_agent(name.agent, |agent| {
            agent.waits += 1;
            agent.owed += room;
        })?;
        let tag = Part::Tag(wait.tag.clone());
        self.write(Key::Agent(name.agent, tag), name.effect)?;
        self.write(deadline(name, &wait), ())?;
        Ok(self.write(row(name), wait)?)
    }

    /// Ends an open wait with `outcome`.
    pub(super) fn resolve(&mut self, name: CallName, outcome: Outcome) -> io::Result<()> {
        let wait = self.close_wait(name)?;
        self.tell(name, wait.tag, wait.chain, outcome)
    }

    /// Ends a turn's wait for a message with this one.
    pub(super) fn receive(
        &mut self,
        name: CallName,
        chain: u16,
        message: Message,
    ) -> io::Result<()> {
        let wait = self.close_wait(name)?;
        self.tell(name, wait.tag, chain, Outcome::Received(message))
    }

    fn tell(&mut self, name: CallName, tag: Name, chain: u16, outcome: Outcome) -> io::Result<()> {
        let event = Event::Resolved {
            wait: name.effect,
            tag,
            outcome,
        };
        self.answer_to(name.agent, name.effect.turn, Queued { chain, event })
    }

    /// Takes away an open wait, without an event.
    pub(super) fn close_wait(&mut self, name: CallName) -> io::Result<Wait> {
        let wait: Wait = read_known(self, &row(name))?;
        self.delete(&row(name))?;
        self.delete(&deadline(name, &wait))?;
        if wait.on == WaitOn::Person {
            self.delete(&Key::Agent(name.agent, Part::Question(name.effect)))?;
        }
        let tag = Key::Agent(name.agent, Part::Tag(wait.tag.clone()));
        if read(self, &tag)? == Some(name.effect) {
            self.delete(&tag)?;
        }
        self.update_agent(name.agent, |agent| {
            agent.waits -= 1;
            agent.owed -= wait.room;
            if let Stage::Open(turn) = &mut agent.stage
                && turn.receiving == Some(name.effect)
            {
                turn.receiving = None;
            }
        })?;
        Ok(wait)
    }

    /// Stops the newest wait with this tag, and says which it was.
    pub(super) fn cancel(&mut self, agent: AgentRef, tag: Name) -> io::Result<Option<EffectId>> {
        let effect: Option<EffectId> = read(self, &Key::Agent(agent, Part::Tag(tag)))?;
        if let Some(effect) = effect {
            self.drop_wait(CallName { agent, effect })?;
        }
        Ok(effect)
    }

    /// Stops waiting, and with it the call that was waited for.
    pub(super) fn drop_wait(&mut self, name: CallName) -> io::Result<()> {
        match self.close_wait(name)?.on {
            WaitOn::Call => self.abandon(name),
            WaitOn::Person | WaitOn::Message | WaitOn::Timer => Ok(()),
        }
    }

    /// The deadline of an open wait has come.
    pub(super) fn time_out(&mut self, name: CallName) -> io::Result<()> {
        let wait: Wait = read_known(self, &row(name))?;
        match wait.on {
            WaitOn::Timer => self.resolve(name, Outcome::Fired),
            WaitOn::Person | WaitOn::Message => self.resolve(name, Outcome::TimedOut),
            WaitOn::Call => {
                let call: Call =
                    read_known(self, &Key::Agent(name.agent, Part::Call(name.effect)))?;
                let outcome = match call.state {
                    CallState::Claimed { .. } | CallState::Unknown { .. } => Outcome::Unknown,
                    CallState::Paused { .. }
                    | CallState::Asking
                    | CallState::Ready { .. }
                    | CallState::Sent { .. } => Outcome::TimedOut,
                };
                self.resolve(name, outcome)?;
                self.abandon(name)
            }
        }
    }

    /// A person answers a question.
    pub(super) fn answer(&mut self, question: CallName, text: Vec<u8>) -> Result<()> {
        let wait: Wait = read(self, &row(question))?.ok_or(Refusal::NoWait)?;
        match wait.on {
            WaitOn::Person if length(&text) > wait.room => Err(Refusal::TooLarge.into()),
            WaitOn::Person => Ok(self.resolve(question, Outcome::Answered(text))?),
            WaitOn::Call | WaitOn::Message | WaitOn::Timer => Err(Refusal::NoWait.into()),
        }
    }

    /// Sets the room for an answer aside, unless it is, and says whether there was enough.
    pub(super) fn set_room_aside(&mut self, name: CallName, room: u64) -> io::Result<bool> {
        let wait: Wait = read_known(self, &row(name))?;
        let more = room - wait.room;
        if state::agent(self, name.agent)?.owed + more > limits::OWED
            || self.crowded(Place::Agent(name.agent), more)?.is_some()
        {
            return Ok(false);
        }
        self.update(row(name), |wait: &mut Wait| wait.room = room)?;
        self.update_agent(name.agent, |agent: &mut Agent| agent.owed += more)?;
        Ok(true)
    }
}

fn row(name: CallName) -> Key {
    Key::Agent(name.agent, Part::Wait(name.effect))
}

fn deadline(name: CallName, wait: &Wait) -> Key {
    Key::Task(Task::Wake(
        wait.deadline,
        Due::Deadline(name.agent, name.effect),
    ))
}
