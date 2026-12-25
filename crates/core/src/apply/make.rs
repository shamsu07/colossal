//! Making boundaries and agents, and messages from outside.

use std::io;

use crate::agent::Agent;
use crate::boundary::{Boundary, Life, Limits, NewBoundary, Prefix};
use crate::changes::Changes;
use crate::error::{Breach, Refusal, Result};
use crate::event::{Body, Message, Origin, length};
use crate::ids::{AgentId, AgentRef, BoundaryId, CallName, Name, Place, RecordNumber};
use crate::key::{Key, Part, Section};
use crate::limits;
use crate::record::{NewAgent, Within};
use crate::rows::read;
use crate::state;
use crate::tree;

use super::step::Halt;

impl Changes<'_> {
    /// Makes the outermost boundary, which there is once.
    pub(super) fn begin(&mut self, new: NewBoundary) -> Result<()> {
        let key = Key::Boundary(BoundaryId::OUTERMOST, Section::Head);
        if read::<Boundary>(self, &key)?.is_some() {
            return Err(Refusal::HasBegun.into());
        }
        if !new.prefix.refines(Prefix::NONE) {
            return Err(Refusal::WrongPrefix.into());
        }
        Ok(self.write(key, Boundary::new(None, new))?)
    }

    pub(super) fn make_boundary(&mut self, parent: BoundaryId, new: NewBoundary) -> Result<()> {
        if !new.prefix.refines(self.boundary(parent)?.prefix) {
            return Err(Refusal::WrongPrefix.into());
        }
        if self.is_too_deep(Place::Boundary(parent))? {
            return Err(Refusal::TooDeep.into());
        }
        let id = BoundaryId::made_by(self.number, 0);
        Ok(self.place_boundary(id, Boundary::new(Some(parent), new))?)
    }

    /// Makes a boundary inside an agent, which knows it by this name.
    pub(super) fn make_own_boundary(
        &mut self,
        effect: CallName,
        name: Name,
        within: &Within,
        limits: Limits,
    ) -> Result<BoundaryId, Halt> {
        let maker = effect.agent;
        let (parent, place) = self.within(maker, within)?;
        let key = Key::Agent(maker, Part::Boundary(name));
        if read::<BoundaryId>(self, &key)?.is_some() {
            return Err(Breach::BoundaryExists.into());
        }
        if self.is_too_deep(place)? {
            return Err(Breach::TooDeep.into());
        }
        self.count_inside(maker)?;
        let id = BoundaryId::made_by(self.number, effect.effect.place);
        let prefix = tree::boundary(self, parent)?.prefix;
        let mut boundary = Boundary::new(Some(parent), NewBoundary { prefix, limits });
        boundary.maker = Some(maker);
        self.place_boundary(id, boundary)?;
        self.write(key, id)?;
        Ok(id)
    }

    fn place_boundary(&mut self, id: BoundaryId, boundary: Boundary) -> io::Result<()> {
        if let Some(parent) = boundary.parent {
            self.write(member(parent, Place::Boundary(id)), ())?;
        }
        self.write(Key::Boundary(id, Section::Head), boundary)
    }

    pub(super) fn make_agent(
        &mut self,
        from: Origin,
        boundary: BoundaryId,
        new: NewAgent,
    ) -> Result<()> {
        if !self.boundary(boundary)?.prefix.covers(new.id) {
            return Err(Refusal::WrongPrefix.into());
        }
        if self.is_taken(new.id)? {
            return Err(Refusal::AgentExists.into());
        }
        if !self.has_program(boundary, new.code)? {
            return Err(Refusal::NoProgram.into());
        }
        if self.is_too_deep(Place::Boundary(boundary))? {
            return Err(Refusal::TooDeep.into());
        }
        if let Some(level) = self.full_of_agents(boundary)? {
            return Err(Refusal::TooManyAgents(level).into());
        }
        let agent = self.settle_in(boundary, &new, None)?;
        self.arrive_from_outside(agent, from, new.text)
    }

    /// Makes an agent inside `maker`, with a first message from it.
    pub(super) fn make_helper(
        &mut self,
        maker: AgentRef,
        within: &Within,
        new: NewAgent,
    ) -> Result<AgentRef, Halt> {
        /// The client, the customer and the family, which are the same for an agent and its helpers.
        const FAMILY: u32 = 40;
        let chain = self.next_chain(maker)?;
        let (boundary, place) = self.within(maker, within)?;
        if new.id.0 >> FAMILY != maker.id.0 >> FAMILY {
            return Err(Breach::OtherFamily.into());
        }
        if self.is_taken(new.id)? {
            return Err(Breach::AgentExists.into());
        }
        if !self.has_program(boundary, new.code)? {
            return Err(Breach::NoProgram.into());
        }
        if self.is_too_deep(place)? {
            return Err(Breach::TooDeep.into());
        }
        if let Some(level) = self.full_of_agents(boundary)? {
            return Err(Breach::TooManyAgents(level).into());
        }
        self.count_inside(maker)?;
        let helper = self.settle_in(boundary, &new, Some(maker))?;
        self.write(Key::Agent(maker, Part::Helper(helper)), ())?;
        let message = Message {
            from: Origin::Agent(maker),
            body: Body::Text(new.text),
        };
        match self.arrive(helper, chain, message)? {
            Some(level) => Err(Breach::NoRoom(level).into()),
            None => Ok(helper),
        }
    }

    /// Where in itself an agent makes something: the nearest boundary, and what is directly around.
    pub(super) fn within(
        &self,
        agent: AgentRef,
        within: &Within,
    ) -> Result<(BoundaryId, Place), Halt> {
        match within {
            Within::Itself => {
                let boundary = state::agent(self, agent)?.boundary;
                Ok((boundary, Place::Agent(agent)))
            }
            Within::Boundary(name) => {
                let id = self.own_boundary(agent, name)?;
                Ok((id, Place::Boundary(id)))
            }
        }
    }

    pub(super) fn own_boundary(&self, agent: AgentRef, name: &Name) -> Result<BoundaryId, Halt> {
        let found = read(self, &Key::Agent(agent, Part::Boundary(name.clone())))?;
        found.ok_or_else(|| Breach::NoBoundary.into())
    }

    /// Counts one more agent or boundary inside an agent.
    fn count_inside(&mut self, agent: AgentRef) -> Result<(), Halt> {
        if state::agent(self, agent)?.inside >= limits::INSIDE {
            return Err(Breach::TooManyInside.into());
        }
        Ok(self.update_agent(agent, |agent| agent.inside += 1)?)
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

    /// A boundary that someone asks for. One that is being deleted is gone for them.
    pub(super) fn boundary(&self, id: BoundaryId) -> Result<Boundary> {
        let found: Option<Boundary> = read(self, &Key::Boundary(id, Section::Head))?;
        let boundary = found.ok_or(Refusal::NoBoundary)?;
        for (_, level) in state::levels(self, id)? {
            if let Life::Ending { .. } = level.life {
                return Err(Refusal::NoBoundary.into());
            }
        }
        Ok(boundary)
    }

    fn is_too_deep(&self, inside: Place) -> io::Result<bool> {
        Ok(tree::path(self, inside)?.len() >= limits::DEPTH)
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
    fn settle_in(
        &mut self,
        boundary: BoundaryId,
        new: &NewAgent,
        maker: Option<AgentRef>,
    ) -> io::Result<AgentRef> {
        let agent = AgentRef {
            id: new.id,
            birth: self.number,
        };
        self.write(Key::Address(agent.id), agent.birth)?;
        self.write(member(boundary, Place::Agent(agent)), ())?;
        let head = Agent::new(boundary, maker, new.code);
        self.count_users(boundary, [None; 2], head.programs())?;
        self.write(Key::Agent(agent, Part::Head), head)?;
        for (level, _) in state::levels(self, boundary)? {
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

pub(super) fn member(boundary: BoundaryId, member: Place) -> Key {
    Key::Boundary(boundary, Section::Member(member))
}
