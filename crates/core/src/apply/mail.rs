//! Events on their way to an agent's next step.
//!
//! Only messages can be refused, and then they wait with their sender. The end of a wait always gets
//! in, since its room was set aside.

use std::io;

use crate::agent::Stage;
use crate::changes::Changes;
use crate::event::{Body, Event, Message, Origin, Outgoing, Queued, Share};
use crate::ids::{AgentRef, CallName, Millis, Place, Time, TurnNumber};
use crate::key::{Key, Part};
use crate::limits;
use crate::rows::{ROW, Rows, read, read_known, walk_agent};
use crate::state;
use crate::task::{Due, Task};
use crate::walls::wall_between;

impl Changes<'_> {
    /// Gives `agent` an event that `turn` asked for. If that turn is over, a later one gets it.
    pub(super) fn answer_to(
        &mut self,
        agent: AgentRef,
        turn: TurnNumber,
        queued: Queued,
    ) -> io::Result<()> {
        let head = state::agent(self, agent)?;
        if head.turn == turn && matches!(head.stage, Stage::Open(_)) {
            self.queue(agent, |number| Part::Event(turn, number), queued)?;
            return self.update_turn(agent, |turn| turn.events += 1);
        }
        self.queue(agent, Part::Late, queued)?;
        self.update_agent(agent, |agent| agent.inbox.events += 1)
    }

    fn queue(
        &mut self,
        agent: AgentRef,
        part: impl FnOnce(u64) -> Part,
        queued: Queued,
    ) -> io::Result<()> {
        let number = state::agent(self, agent)?.next_number;
        self.write(Key::Agent(agent, part(number)), queued)?;
        self.update_agent(agent, |agent| agent.next_number += 1)
    }

    /// Gives a living agent a message, or returns the level that has no room for it.
    pub(super) fn arrive(
        &mut self,
        to: AgentRef,
        chain: u16,
        message: Message,
    ) -> io::Result<Option<Place>> {
        let head = state::agent(self, to)?;
        let bytes = message.bytes();
        let key = Key::Agent(to, Part::Share(message.from.sender()));
        let mut share: Share = read(self, &key)?.unwrap_or_default();
        share.messages += 1;
        share.bytes += bytes;
        if head.inbox.messages >= limits::INBOX
            || head.inbox.message_bytes + bytes > limits::INBOX_BYTES
            || share.messages > limits::INBOX / limits::SHARES
            || share.bytes > limits::INBOX_BYTES / u64::from(limits::SHARES)
        {
            return Ok(Some(Place::Agent(to)));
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
            agent.inbox.events += 1;
            agent.inbox.messages += 1;
            agent.inbox.message_bytes += bytes;
        })?;
        let event = Event::Message(message);
        self.queue(to, Part::Inbox, Queued { chain, event })?;
        Ok(None)
    }

    /// Takes an event out of the inbox.
    pub(super) fn leave_inbox(
        &mut self,
        agent: AgentRef,
        part: &Part,
        event: &Event,
    ) -> io::Result<()> {
        self.delete(&Key::Agent(agent, part.clone()))?;
        self.update_agent(agent, |agent| agent.inbox.events -= 1)?;
        let Event::Message(message) = event else {
            return Ok(());
        };
        let bytes = message.bytes();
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
        let messages = Part::Inbox(0)..Part::Late(0);
        let first = walk_agent(self, agent.rows(messages), Some).next();
        let Some((part, queued)): Option<(_, Queued)> = first.transpose()? else {
            return Ok(());
        };
        self.leave_inbox(agent, &part, &queued.event)?;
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
            self.deliver_later(from, to, self.now)?;
        }
        Ok(())
    }

    /// Tries the messages from one agent to another again.
    pub(super) fn deliver(&mut self, from: AgentRef, to: AgentRef) -> io::Result<()> {
        for _ in 0..limits::ROWS_AT_ONCE {
            let Some((number, mail)) = self.outgoing(from, to, 1)?.pop() else {
                return Ok(());
            };
            if self.effort >= limits::BYTES_AT_ONCE {
                break;
            }
            let sent = mail.sent;
            if !self.hand_over(from, to, mail)? {
                return self.deliver_later(from, to, sent);
            }
            self.delete(&Key::Agent(from, Part::Outgoing(to, number)))?;
        }
        if !self.outgoing(from, to, 1)?.is_empty() {
            self.deliver_later(from, to, self.now)?;
        }
        Ok(())
    }

    fn deliver_later(&mut self, from: AgentRef, to: AgentRef, sent: Time) -> io::Result<()> {
        let time = self.next_try(sent);
        self.write(Key::Task(Task::Wake(time, Due::Deliver(from, to))), ())
    }

    /// When to look for room again: after as long as was waited already, within bounds. There may never
    /// be room, and trying isn't free.
    pub(super) fn next_try(&self, since: Time) -> Time {
        let waited = Millis(self.now.0.saturating_sub(since.0));
        self.now
            .after(waited.clamp(limits::NO_ROOM, limits::NO_ROOM_LONG))
    }

    /// Whether the message is off its sender's hands: it arrived, or it came back. That tells the same
    /// whether nobody lives there or a wall is in the way.
    fn hand_over(&mut self, from: AgentRef, to: AgentRef, mail: Outgoing) -> io::Result<bool> {
        if state::find_living(self, to)?.is_some() && wall_between(self, from, to)?.is_none() {
            let sender = state::agent(self, from)?;
            let message = Message {
                from: if sender.maker == Some(to) {
                    Origin::Helper(from, sender.name.clone())
                } else {
                    Origin::Agent(from)
                },
                body: mail.body,
            };
            return Ok(self.arrive(to, mail.chain, message)?.is_none());
        }
        let is_text = matches!(mail.body, Body::Text(_));
        if is_text && state::find_living(self, from)?.is_some() {
            let queued = Queued {
                chain: mail.chain,
                event: Event::Returned { to: mail.to },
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
