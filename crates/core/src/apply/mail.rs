//! Events on their way to an agent's next step.
//!
//! Only messages can be refused, and then they wait with their sender. The end of a wait always gets
//! in, since its room was set aside.

use std::io;

use crate::agent::Stage;
use crate::changes::Changes;
use crate::error::Level;
use crate::event::{Body, Event, Message, Origin, Outgoing, Queued, Share};
use crate::ids::{AgentRef, CallName, Place, TurnNumber};
use crate::key::{Key, Part};
use crate::limits;
use crate::rows::{ROW, Rows, read, read_known, walk_agent};
use crate::state;
use crate::task::{Due, Task};
use crate::walls::wall_between;

/// Where an event waits.
#[derive(Clone, Copy)]
enum Queue {
    /// For the next step of the open turn.
    Turn,
    /// For the next turn.
    Inbox,
}

impl Changes<'_> {
    /// Gives `agent` an event that `turn` asked for. If that turn is over, a later one gets it.
    pub(super) fn answer_to(
        &mut self,
        agent: AgentRef,
        turn: TurnNumber,
        queued: Queued,
    ) -> io::Result<()> {
        let head = state::agent(self, agent)?;
        let is_open = matches!(head.stage, Stage::Open(_)) && head.turn == turn;
        self.queue(
            agent,
            if is_open { Queue::Turn } else { Queue::Inbox },
            queued,
        )
    }

    fn queue(&mut self, agent: AgentRef, queue: Queue, queued: Queued) -> io::Result<()> {
        let number = state::agent(self, agent)?.next_number;
        let part = match queue {
            Queue::Turn => Part::Event(number),
            Queue::Inbox => Part::Inbox(number),
        };
        self.write(Key::Agent(agent, part), queued)?;
        self.update_agent(agent, |agent| {
            agent.next_number += 1;
            match (&mut agent.stage, queue) {
                (Stage::Open(turn), Queue::Turn) => turn.events += 1,
                (Stage::Open(_), Queue::Inbox)
                | (Stage::Idle | Stage::Ended, Queue::Turn | Queue::Inbox) => {
                    agent.inbox.events += 1;
                }
            }
        })
    }

    /// Gives a living agent a message, or returns the level that has no room for it.
    pub(super) fn arrive(
        &mut self,
        to: AgentRef,
        chain: u16,
        message: Message,
    ) -> io::Result<Option<Level>> {
        let head = state::agent(self, to)?;
        let bytes = message.body.bytes();
        let key = Key::Agent(to, Part::Share(message.from.sender()));
        let mut share: Share = read(self, &key)?.unwrap_or_default();
        share.messages += 1;
        share.bytes += bytes;
        if head.inbox.messages >= limits::INBOX
            || head.inbox.message_bytes + bytes > limits::INBOX_BYTES
            || share.messages > limits::INBOX / limits::SHARES
            || share.bytes > limits::INBOX_BYTES / u64::from(limits::SHARES)
        {
            return Ok(Some(Level::Agent));
        }
        if let Some(level) = self.crowded(Place::Agent(to), ROW + bytes)? {
            return Ok(Some(level));
        }
        if let Stage::Open(turn) = head.stage
            && let Some(effect) = turn.receiving
        {
            self.receive(CallName { agent: to, effect }, chain, message)?;
            return Ok(None);
        }
        self.write(key, share)?;
        self.update_agent(to, |agent| {
            agent.inbox.messages += 1;
            agent.inbox.message_bytes += bytes;
        })?;
        let event = Event::Message(message);
        self.queue(to, Queue::Inbox, Queued { chain, event })?;
        Ok(None)
    }

    /// Takes an event out of the inbox.
    pub(super) fn leave_inbox(
        &mut self,
        agent: AgentRef,
        number: u64,
        event: &Event,
    ) -> io::Result<()> {
        self.delete(&Key::Agent(agent, Part::Inbox(number)))?;
        self.update_agent(agent, |agent| agent.inbox.events -= 1)?;
        let Event::Message(message) = event else {
            return Ok(());
        };
        let bytes = message.body.bytes();
        let key = Key::Agent(agent, Part::Share(message.from.sender()));
        let mut share: Share = read_known(self, &key)?;
        share.messages -= 1;
        share.bytes -= bytes;
        if share.messages == 0 {
            self.delete(&key)?;
        } else {
            self.write(key, share)?;
        }
        self.update_agent(agent, |agent| {
            agent.inbox.messages -= 1;
            agent.inbox.message_bytes -= bytes;
        })
    }

    /// Gives the open turn, which waits for a message, the first one in the inbox if there is one.
    pub(super) fn receive_from_inbox(&mut self, wait: CallName) -> io::Result<()> {
        let agent = wait.agent;
        if state::agent(self, agent)?.inbox.messages == 0 {
            return Ok(());
        }
        let inbox = Part::Inbox(0)..Part::Event(0);
        let first = walk_agent(self, agent.rows(inbox), |part| {
            if let Part::Inbox(number) = part {
                Some(number)
            } else {
                None
            }
        })
        .find(|row: &io::Result<(u64, Queued)>| match row {
            Ok((_, queued)) => matches!(queued.event, Event::Message(_)),
            Err(_) => true,
        })
        .transpose()?;
        let Some((number, queued)) = first else {
            return Ok(());
        };
        self.leave_inbox(agent, number, &queued.event)?;
        if let Event::Message(message) = queued.event {
            self.receive(wait, queued.chain, message)?;
        }
        Ok(())
    }

    /// Sends a message on, or keeps it with its sender while the receiver has no room. Messages from
    /// one agent to another stay in order.
    pub(super) fn post(&mut self, from: AgentRef, to: AgentRef, mail: Outgoing) -> io::Result<()> {
        let is_first = self.outgoing(from, to, 1)?.is_empty();
        if is_first && self.hand_over(from, to, mail.clone())? {
            return Ok(());
        }
        let number = state::agent(self, from)?.next_number;
        self.update_agent(from, |agent| agent.next_number += 1)?;
        self.write(Key::Agent(from, Part::Outgoing(to, number)), mail)?;
        if is_first {
            self.deliver_later(from, to)?;
        }
        Ok(())
    }

    /// Tries the messages from one agent to another again.
    pub(super) fn deliver(&mut self, from: AgentRef, to: AgentRef) -> io::Result<()> {
        for (number, mail) in self.outgoing(from, to, limits::ROWS_AT_ONCE)? {
            if !self.hand_over(from, to, mail)? {
                break;
            }
            self.delete(&Key::Agent(from, Part::Outgoing(to, number)))?;
        }
        if !self.outgoing(from, to, 1)?.is_empty() {
            self.deliver_later(from, to)?;
        }
        Ok(())
    }

    fn deliver_later(&mut self, from: AgentRef, to: AgentRef) -> io::Result<()> {
        let time = self.now.after(limits::NO_ROOM);
        self.write(Key::Task(Task::Wake(time, Due::Deliver(from, to))), ())
    }

    /// Whether the message is off its sender's hands: it arrived, or it came back. That tells the same
    /// whether nobody lives there or a wall is in the way.
    fn hand_over(&mut self, from: AgentRef, to: AgentRef, mail: Outgoing) -> io::Result<bool> {
        if state::find_living(self, to)?.is_some() && wall_between(self, from, to)?.is_none() {
            let message = Message {
                from: Origin::Agent(from),
                body: mail.body,
            };
            return Ok(self.arrive(to, mail.chain, message)?.is_none());
        }
        let is_text = matches!(mail.body, Body::Text(_));
        if is_text && state::find_living(self, from)?.is_some() {
            let queued = Queued {
                chain: mail.chain,
                event: Event::Returned { to: to.id },
            };
            self.answer_to(from, mail.turn, queued)?;
        }
        Ok(true)
    }

    /// The first `most` messages from one agent that wait for room at the other.
    fn outgoing(
        &self,
        from: AgentRef,
        to: AgentRef,
        most: usize,
    ) -> io::Result<Vec<(u64, Outgoing)>> {
        let parts = Part::Outgoing(to, 0)..Part::Outgoing(to, u64::MAX);
        walk_agent(self, from.rows(parts), |part| {
            if let Part::Outgoing(_, number) = part {
                Some(number)
            } else {
                None
            }
        })
        .take(most)
        .collect()
    }
}
