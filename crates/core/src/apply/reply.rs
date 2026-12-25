//! Requests that were accepted, what became of them, and when they are forgotten.

use std::io;

use crate::agent::SavedStep;
use crate::changes::Changes;
use crate::command::Request;
use crate::event::{Event, Queued};
use crate::ids::{AgentRef, Caller, RequestId, Time, TurnNumber};
use crate::key::{Key, Part};
use crate::limits;
use crate::receipt::{Fate, Receipt};
use crate::rows::walk_agent;
use crate::task::{Due, Task};

impl Changes<'_> {
    /// Remembers a request that this record accepts.
    pub(super) fn remember(&mut self, request: Request, fate: Fate) -> io::Result<()> {
        let receipt = Receipt {
            record: self.number,
            digest: request.digest,
            fate,
        };
        self.write(Key::Request(request.caller, request.id), receipt)?;
        if fate == Fate::Waiting {
            return Ok(());
        }
        let time = request.id.made.after(limits::REQUEST);
        self.forget_at(time, (request.caller, request.id))
    }

    /// Settles requests that waited, and returns when the last of them is forgotten.
    pub(super) fn settle_requests(
        &mut self,
        requests: &[(Caller, RequestId)],
        fate: Fate,
    ) -> io::Result<Time> {
        let mut last = self.now;
        for &(caller, id) in requests {
            self.update(Key::Request(caller, id), |receipt: &mut Receipt| {
                receipt.fate = fate;
            })?;
            let time = id.made.max(self.now).after(limits::REQUEST);
            self.forget_at(time, (caller, id))?;
            last = last.max(time);
        }
        Ok(last)
    }

    fn forget_at(&mut self, time: Time, (caller, id): (Caller, RequestId)) -> io::Result<()> {
        self.write(Key::Task(Task::Wake(time, Due::Forget(caller, id))), ())
    }

    /// Gives this reply to all whose messages the turn took in.
    pub(super) fn reply(
        &mut self,
        (agent, turn): (AgentRef, TurnNumber),
        requests: &[(Caller, RequestId)],
        reply: Vec<u8>,
    ) -> io::Result<()> {
        if requests.is_empty() {
            return Ok(());
        }
        let time = self.settle_requests(requests, Fate::Answered(agent, turn))?;
        self.write(Key::Agent(agent, Part::Reply(turn)), reply)?;
        self.write(Key::Task(Task::Wake(time, Due::DropReply(agent, turn))), ())
    }

    /// The requests whose messages the saved steps of a turn took in.
    pub(super) fn requests_of(
        &self,
        agent: AgentRef,
        turn: TurnNumber,
    ) -> io::Result<Vec<(Caller, RequestId)>> {
        let mut requests = Vec::new();
        for step in walk_agent(self, agent.rows(Part::steps(turn)), |_| Some(())) {
            let ((), step): ((), SavedStep) = step?;
            requests.extend(step.events.iter().filter_map(Event::request));
        }
        Ok(requests)
    }

    /// Tells whoever wrote to an agent that ended before it took the message in. A full inbox takes
    /// several goes.
    pub(super) fn give_up(&mut self, agent: AgentRef, first: u64) -> io::Result<()> {
        let parts = Part::Inbox(first)..Part::Event(0);
        let messages = walk_agent(self, agent.rows(parts), |part| {
            if let Part::Inbox(number) = part {
                Some(number)
            } else {
                None
            }
        });
        let messages: Vec<(u64, Queued)> = messages
            .take(limits::ROWS_AT_ONCE)
            .collect::<io::Result<_>>()?;
        let requests: Vec<_> = messages
            .iter()
            .filter_map(|(_, queued)| queued.event.request())
            .collect();
        self.settle_requests(&requests, Fate::PutAside)?;
        match messages.last() {
            Some((last, _)) if messages.len() == limits::ROWS_AT_ONCE => {
                let next = Due::GiveUp(agent, last + 1);
                self.write(Key::Task(Task::Wake(self.now, next)), ())
            }
            Some(_) | None => Ok(()),
        }
    }

    /// The reply of a turn that everyone has forgotten.
    pub(super) fn drop_reply(&mut self, agent: AgentRef, turn: TurnNumber) -> io::Result<()> {
        self.delete_all(&agent.rows(Part::Reply(turn)..Part::Reply(turn.next())), 1)?;
        Ok(())
    }
}
