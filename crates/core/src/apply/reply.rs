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

    /// Empties the inbox of an agent that ended, and tells whoever wrote to it. A full one takes
    /// several goes.
    pub(super) fn give_up(&mut self, agent: AgentRef) -> io::Result<()> {
        let inbox = Part::Inbox(0)..Part::Event(0);
        let events = walk_agent(self, agent.rows(inbox), |part| {
            if let Part::Inbox(number) = part {
                Some(number)
            } else {
                None
            }
        });
        let events: Vec<(u64, Queued)> = events
            .take(limits::ROWS_AT_ONCE)
            .collect::<io::Result<_>>()?;
        for (number, queued) in &events {
            self.settle_requests(queued.event.request().as_slice(), Fate::PutAside)?;
            self.leave_inbox(agent, *number, &queued.event)?;
        }
        if events.len() < limits::ROWS_AT_ONCE {
            return Ok(());
        }
        self.write(Key::Task(Task::Wake(self.now, Due::GiveUp(agent))), ())
    }

    /// The reply of a turn that everyone has forgotten.
    pub(super) fn drop_reply(&mut self, agent: AgentRef, turn: TurnNumber) -> io::Result<()> {
        self.delete_all(&agent.rows(Part::Reply(turn)..Part::Reply(turn.next())), 1)?;
        Ok(())
    }
}
