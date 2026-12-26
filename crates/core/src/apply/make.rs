//! Making boundaries and agents, and messages from outside.

use std::io;

use crate::agent::{Agent, Deed};
use crate::boundary::{Boundary, Life, Prefix};
use crate::budget::Limits;
use crate::changes::Changes;
use crate::error::{Breach, Refusal, Result};
use crate::event::{Body, Message, Origin, length};
use crate::ids::{AgentId, AgentRef, BoundaryId, CallName, Caller, Digest, Name, Place};
use crate::key::{Key, Part, Section};
use crate::limits;
use crate::names::{HashKey, Resident, find_helper, resident};
use crate::people::{Person, Right};
use crate::program::find_program;
use crate::record::{NewAgent, Setup, Within};
use crate::rows::{Row, Rows, damaged, read};
use crate::state;
use crate::tree;

use super::step::Halt;

impl Changes<'_> {
    /// Makes the outermost boundary, which there is once, and the first person in it.
    pub(super) fn begin(
        &mut self,
        hash_key: HashKey,
        limits: Limits,
        name: Name,
        key: Digest,
    ) -> Result<()> {
        let Caller { home, number } = Caller::FIRST;
        let head = Key::Boundary(home, Section::Head);
        if read::<Boundary>(self, &head)?.is_some() {
            return Err(Refusal::HasBegun.into());
        }
        if !name.is_proper() {
            return Err(Refusal::BadName.into());
        }
        self.write(Key::HashKey, hash_key)?;
        let boundary = Boundary::new(None, Name::default(), Prefix::NONE, limits);
        self.write(head, boundary)?;
        let rights = Right::ALL.into();
        let person = Person { name, key, rights };
        Ok(self.write(Key::Boundary(home, Section::Person(number)), person)?)
    }

    pub(super) fn make_boundary(
        &mut self,
        parent: BoundaryId,
        name: Name,
        limits: Limits,
    ) -> Result<()> {
        let around = self.boundary_for_people(parent)?;
        if !name.is_proper() {
            return Err(Refusal::BadName.into());
        }
        let key = Key::Boundary(parent, Section::Boundary(name.clone()));
        if self.get(&key)?.is_some() {
            return Err(Refusal::BoundaryExists.into());
        }
        if self.is_too_deep(Place::Boundary(parent))? {
            return Err(Refusal::TooDeep.into());
        }
        let more = key.bytes(&Row::Made(parent));
        if let Some(level) = self.crowded(Place::Boundary(parent), more)? {
            return Err(Refusal::NoRoom(level).into());
        }
        let id = BoundaryId::made_by(self.number, 0);
        let prefix = around.prefix.inside(HashKey::of(self)?.number(id));
        self.write(key, id)?;
        Ok(self.place_boundary(id, Boundary::new(Some(parent), name, prefix, limits))?)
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
        let key = Key::Agent(maker, Part::Boundary(name.clone()));
        if read::<BoundaryId>(self, &key)?.is_some() {
            return Err(Breach::BoundaryExists.into());
        }
        if self.is_too_deep(place)? {
            return Err(Breach::TooDeep.into());
        }
        self.count_inside(maker)?;
        let id = BoundaryId::made_by(self.number, effect.effect.place);
        let prefix = tree::boundary(self, parent)?.prefix;
        let boundary = Boundary {
            maker: Some(maker),
            ..Boundary::new(Some(parent), name, prefix, limits)
        };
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

    /// Makes an agent that people name, with a first message from them.
    pub(super) fn make_agent(
        &mut self,
        from: Origin,
        boundary: BoundaryId,
        new: NewAgent,
    ) -> Result<()> {
        let prefix = self.boundary(boundary)?.prefix;
        match resident(self, boundary, prefix, &new.name)? {
            Resident::Nobody(id) => self.make_agent_at(id, from, boundary, new),
            Resident::TheAgent(_) => Err(Refusal::AgentExists.into()),
            Resident::Another => Err(Refusal::NameMeets.into()),
        }
    }

    fn make_agent_at(
        &mut self,
        id: AgentId,
        from: Origin,
        boundary: BoundaryId,
        new: NewAgent,
    ) -> Result<()> {
        if !new.name.is_proper() {
            return Err(Refusal::BadName.into());
        }
        let program = find_program(self, boundary, &new.setup.program)?;
        let (program, _) = program.ok_or(Refusal::NoProgram)?;
        if self.is_too_deep(Place::Boundary(boundary))? {
            return Err(Refusal::TooDeep.into());
        }
        if let Some(level) = self.full_of_agents(Place::Boundary(boundary))? {
            return Err(Refusal::TooManyAgents(level).into());
        }
        let agent = self.settle_in(
            id,
            Agent::new(new.name, boundary, None, program, new.setup.limits),
        )?;
        self.arrive_from_outside(agent, from, new.text)
    }

    /// Makes an agent inside `maker`, with a first message from it.
    pub(super) fn make_helper(
        &mut self,
        maker: AgentRef,
        within: &Within,
        new: NewAgent,
    ) -> Result<Deed, Halt> {
        let chain = self.next_chain(maker)?;
        let (boundary, place) = self.within(maker, within)?;
        if find_helper(self, maker, &new.name)?.is_some() {
            return Err(Breach::HelperExists.into());
        }
        let program = find_program(self, boundary, &new.setup.program)?;
        let (program, _) = program.ok_or(Breach::NoProgram)?;
        if self.is_too_deep(place)? {
            return Err(Breach::TooDeep.into());
        }
        if let Some(level) = self.full_of_agents(place)? {
            return Err(Breach::TooManyAgents(level).into());
        }
        self.count_inside(maker)?;
        let id = self.free_id(maker, &new.name)?;
        let name = new.name;
        let helper = Agent::new(
            name.clone(),
            boundary,
            Some(maker),
            program,
            new.setup.limits,
        );
        let helper = self.settle_in(id, helper)?;
        self.write(Key::Agent(maker, Part::Helper(name.clone())), helper)?;
        let message = Message {
            from: Origin::Agent(maker),
            body: Body::Text(new.text),
        };
        match self.arrive(helper, chain, message)? {
            Some(level) => Err(Breach::NoRoom(level).into()),
            None => Ok(Deed::Made { name, helper }),
        }
    }

    /// An id for a helper with this name. Its maker can't do anything about ids that are taken.
    fn free_id(&self, maker: AgentRef, name: &Name) -> io::Result<AgentId> {
        for id in HashKey::of(self)?.helper(maker, name) {
            if self.get(&Key::Address(id))?.is_none() {
                return Ok(id);
            }
        }
        Err(damaged("a family without a free id"))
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
        Ok(self.update_agent(agent, |agent| {
            agent.inside += 1;
            agent.made += 1;
        })?)
    }

    /// A message to an agent that people named, or to a new one if it may be made.
    pub(super) fn message(
        &mut self,
        from: Origin,
        (boundary, name): (BoundaryId, &Name),
        text: Vec<u8>,
        otherwise_make: Option<Setup>,
    ) -> Result<()> {
        let prefix = self.boundary(boundary)?.prefix;
        match (resident(self, boundary, prefix, name)?, otherwise_make) {
            (Resident::TheAgent(agent), _) => self.arrive_from_outside(agent, from, text),
            (Resident::Nobody(id), Some(setup)) => {
                let name = name.clone();
                let new = NewAgent { name, setup, text };
                self.make_agent_at(id, from, boundary, new)
            }
            (Resident::Nobody(_), None) => Err(Refusal::NoAgent.into()),
            (Resident::Another, _) => Err(Refusal::NameMeets.into()),
        }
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
        for (_, level) in state::boundaries(self, id)? {
            if let Life::Ending { .. } = level.life {
                return Err(Refusal::NoBoundary.into());
            }
        }
        Ok(boundary)
    }

    /// An agent may delete what it made at any time, and may not hide it from those who can read the
    /// agent. So people have their own things elsewhere.
    pub(super) fn boundary_for_people(&self, id: BoundaryId) -> Result<Boundary> {
        let boundary = self.boundary(id)?;
        if boundary.maker.is_some() {
            return Err(Refusal::MadeByAgent.into());
        }
        Ok(boundary)
    }

    fn is_too_deep(&self, inside: Place) -> io::Result<bool> {
        Ok(tree::levels(self, inside)?.len() >= limits::DEPTH)
    }

    /// Gives a new agent its address, which must be free, and its place in its boundary.
    fn settle_in(&mut self, id: AgentId, head: Agent) -> io::Result<AgentRef> {
        let (birth, boundary) = (self.number, head.boundary);
        let agent = AgentRef { id, birth };
        self.write(Key::Address(id), birth)?;
        self.write(member(boundary, Place::Agent(agent)), ())?;
        self.count_agent(boundary, &head.program, |agents| agents + 1)?;
        self.write(Key::Agent(agent, Part::Head), head)?;
        if let Some(around) = tree::around(self, Place::Agent(agent))? {
            self.update_budgets(around, |budget| budget.agents += 1)?;
        }
        Ok(agent)
    }
}

pub(super) fn member(boundary: BoundaryId, member: Place) -> Key {
    Key::Boundary(boundary, Section::Member(member))
}
