//! Boundaries, agents and messages from outside, each request accepted once.

use std::io;

use crate::agent::Agent;
use crate::boundary::Boundary;
use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::event::{Body, Message, Sender, length};
use crate::ids::{AgentId, AgentRef, BoundaryId, RecordNumber};
use crate::limits;
use crate::record::{NewAgent, Request};
use crate::rows::{Key, Part, Receipt, read};
use crate::state;
use crate::task::{Due, Task};

impl Changes<'_> {
    pub(super) fn make_boundary(&mut self, id: BoundaryId, boundary: Boundary) -> Result<()> {
        if read::<Boundary>(self, &Key::Boundary(id))?.is_some() {
            return Err(Refusal::BoundaryExists.into());
        }
        if let Some(parent) = boundary.parent {
            self.boundary(parent)?;
            if state::levels(self, parent)?.len() >= limits::DEPTH {
                return Err(Refusal::TooDeep.into());
            }
        }
        Ok(self.write(Key::Boundary(id), boundary)?)
    }

    pub(super) fn make_agent(&mut self, request: Request, new: NewAgent) -> Result<()> {
        self.accept(request)?;
        self.boundary(new.boundary)?;
        if self.is_taken(new.id)? {
            return Err(Refusal::AgentExists.into());
        }
        if let Some(level) = self.full_of_agents(new.boundary)? {
            return Err(Refusal::TooManyAgents(level).into());
        }
        let agent = self.settle_in(&new, None)?;
        self.arrive_from_outside(agent, request, new.text)
    }

    pub(super) fn message(&mut self, request: Request, to: AgentId, text: Vec<u8>) -> Result<()> {
        self.accept(request)?;
        let birth: RecordNumber = read(self, &Key::Address(to))?.ok_or(Refusal::NoAgent)?;
        self.arrive_from_outside(AgentRef { id: to, birth }, request, text)
    }

    fn arrive_from_outside(
        &mut self,
        agent: AgentRef,
        request: Request,
        text: Vec<u8>,
    ) -> Result<()> {
        if length(&text) > limits::VALUE {
            return Err(Refusal::TooLarge.into());
        }
        let message = Message {
            from: Sender::Outside(request.caller),
            body: Body::Text(text),
        };
        match self.arrive(agent, 0, message)? {
            Some(level) => Err(Refusal::NoRoom(level).into()),
            None => Ok(()),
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

    pub(super) fn is_taken(&self, id: AgentId) -> io::Result<bool> {
        Ok(read::<RecordNumber>(self, &Key::Address(id))?.is_some())
    }

    /// The innermost level that can't take another agent.
    pub(super) fn full_of_agents(&self, boundary: BoundaryId) -> io::Result<Option<BoundaryId>> {
        let levels = state::levels(self, boundary)?;
        let full = |boundary: &Boundary| boundary.agents >= boundary.limits.agents;
        Ok(levels
            .into_iter()
            .find(|(_, boundary)| full(boundary))
            .map(|(level, _)| level))
    }

    /// Gives a new agent its address and its place in the boundary, all of which must be free.
    pub(super) fn settle_in(
        &mut self,
        new: &NewAgent,
        maker: Option<AgentRef>,
    ) -> io::Result<AgentRef> {
        let agent = AgentRef {
            id: new.id,
            birth: self.number,
        };
        self.write(Key::Address(agent.id), agent.birth)?;
        let head = Agent::new(new.boundary, maker, new.code);
        self.write(Key::Agent(agent, Part::Head), head)?;
        for (level, _) in state::levels(self, new.boundary)? {
            self.update(Key::Boundary(level), |boundary: &mut Boundary| {
                boundary.agents += 1;
            })?;
        }
        Ok(agent)
    }
}
