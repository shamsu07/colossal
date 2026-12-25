//! Making boundaries and agents, and messages from outside.

use std::io;

use crate::agent::Agent;
use crate::boundary::Boundary;
use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::event::{Body, Message, Origin, length};
use crate::ids::{AgentId, AgentRef, BoundaryId, RecordNumber};
use crate::key::{Key, Part, Section};
use crate::limits;
use crate::record::NewAgent;
use crate::rows::read;
use crate::state;

impl Changes<'_> {
    pub(super) fn make_boundary(&mut self, id: BoundaryId, boundary: Boundary) -> Result<()> {
        if read::<Boundary>(self, &Key::Boundary(id, Section::Head))?.is_some() {
            return Err(Refusal::BoundaryExists.into());
        }
        if let Some(parent) = boundary.parent {
            self.boundary(parent)?;
            if state::levels(self, parent)?.len() >= limits::DEPTH {
                return Err(Refusal::TooDeep.into());
            }
        }
        Ok(self.write(Key::Boundary(id, Section::Head), boundary)?)
    }

    pub(super) fn make_agent(&mut self, from: Origin, new: NewAgent) -> Result<()> {
        self.boundary(new.boundary)?;
        if self.is_taken(new.id)? {
            return Err(Refusal::AgentExists.into());
        }
        if !self.has_program(new.boundary, new.code)? {
            return Err(Refusal::NoProgram.into());
        }
        if let Some(level) = self.full_of_agents(new.boundary)? {
            return Err(Refusal::TooManyAgents(level).into());
        }
        let agent = self.settle_in(&new, None)?;
        self.arrive_from_outside(agent, from, new.text)
    }

    pub(super) fn message(&mut self, from: Origin, to: AgentId, text: Vec<u8>) -> Result<()> {
        let birth: RecordNumber = read(self, &Key::Address(to))?.ok_or(Refusal::NoAgent)?;
        self.arrive_from_outside(AgentRef { id: to, birth }, from, text)
    }

    fn arrive_from_outside(&mut self, agent: AgentRef, from: Origin, text: Vec<u8>) -> Result<()> {
        if length(&text) > limits::VALUE {
            return Err(Refusal::TooLarge.into());
        }
        let message = Message {
            from,
            body: Body::Text(text),
        };
        match self.arrive(agent, 0, message)? {
            Some(level) => Err(Refusal::NoRoom(level).into()),
            None => Ok(()),
        }
    }

    pub(super) fn boundary(&self, id: BoundaryId) -> Result<Boundary> {
        Ok(read(self, &Key::Boundary(id, Section::Head))?.ok_or(Refusal::NoBoundary)?)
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
        self.count_users(new.boundary, [None; 2], head.programs())?;
        self.write(Key::Agent(agent, Part::Head), head)?;
        for (level, _) in state::levels(self, new.boundary)? {
            self.update(
                Key::Boundary(level, Section::Head),
                |boundary: &mut Boundary| {
                    boundary.agents += 1;
                },
            )?;
        }
        Ok(agent)
    }
}
