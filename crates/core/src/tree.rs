//! The tree of boundaries and agents: what is inside what.
//!
//! An agent is a boundary too. What it makes is inside it, and so a helper is either directly inside
//! its maker or in a boundary that its maker made there.

use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;

use crate::agent::Agent;
use crate::boundary::{Boundary, Life};
use crate::budget::Budget;
use crate::ids::{AgentRef, BoundaryId, Name, Place};
use crate::key::{Key, Part, Section};
use crate::rows::{Row, Rows, read_known, walk};
use crate::state;

/// The row of a place itself.
pub(crate) enum Head {
    Boundary(Arc<Boundary>),
    Agent(Arc<Agent>),
}

impl Head {
    pub(crate) fn budget(&self) -> &Budget {
        match self {
            Self::Boundary(boundary) => &boundary.budget,
            Self::Agent(agent) => &agent.budget,
        }
    }

    pub(crate) fn budget_mut(&mut self) -> &mut Budget {
        match self {
            Self::Boundary(boundary) => &mut Arc::make_mut(boundary).budget,
            Self::Agent(agent) => &mut Arc::make_mut(agent).budget,
        }
    }

    pub(crate) fn name(&self) -> &Name {
        match self {
            Self::Boundary(boundary) => &boundary.name,
            Self::Agent(agent) => &agent.name,
        }
    }

    /// What is directly around it, or None for the outermost boundary.
    fn around(&self, rows: &dyn Rows) -> io::Result<Option<Place>> {
        let (maker, nearest) = match self {
            Self::Boundary(boundary) => (boundary.maker, boundary.parent),
            Self::Agent(agent) => (agent.maker, Some(agent.boundary)),
        };
        let Some(nearest) = nearest else {
            return Ok(None);
        };
        Ok(Some(match maker {
            Some(maker) if boundary(rows, nearest)?.maker != Some(maker) => Place::Agent(maker),
            Some(_) | None => Place::Boundary(nearest),
        }))
    }
}

impl From<Head> for Row {
    fn from(head: Head) -> Self {
        match head {
            Head::Boundary(boundary) => boundary.into(),
            Head::Agent(agent) => agent.into(),
        }
    }
}

/// Of a place that others say is there.
fn head(rows: &dyn Rows, place: Place) -> io::Result<Head> {
    Ok(match place {
        Place::Boundary(id) => Head::Boundary(boundary(rows, id)?),
        Place::Agent(agent) => Head::Agent(state::agent(rows, agent)?),
    })
}

/// What is directly around `place`, or None for the outermost boundary.
pub fn around(rows: &dyn Rows, place: Place) -> io::Result<Option<Place>> {
    head(rows, place)?.around(rows)
}

/// `place` and everything around it, the innermost first.
pub(crate) fn levels(rows: &dyn Rows, place: Place) -> io::Result<Vec<(Place, Head)>> {
    let mut levels = Vec::new();
    let mut next = Some(place);
    while let Some(place) = next {
        let head = head(rows, place)?;
        next = head.around(rows)?;
        levels.push((place, head));
    }
    Ok(levels)
}

/// A boundary that others say is there.
pub(crate) fn boundary(rows: &dyn Rows, id: BoundaryId) -> io::Result<Arc<Boundary>> {
    read_known(rows, &Key::Boundary(id, Section::Head))
}

/// Whether agents in `boundary` take steps and make calls. One boundary that is paused or being
/// deleted stops everything inside.
pub fn is_running(rows: &dyn Rows, boundary: BoundaryId) -> io::Result<bool> {
    let levels = state::boundaries(rows, boundary)?;
    Ok(levels.iter().all(|(_, it)| it.life == Life::Running))
}

/// The outermost one that is paused, of `boundary` and all around it.
pub fn paused(rows: &dyn Rows, boundary: BoundaryId) -> io::Result<Option<BoundaryId>> {
    let levels = state::boundaries(rows, boundary)?;
    let paused = levels.iter().rfind(|(_, it)| it.life == Life::Paused);
    Ok(paused.map(|(id, _)| *id))
}

/// Whether an agent is inside one of these boundaries.
pub fn is_inside(
    rows: &dyn Rows,
    agent: AgentRef,
    boundaries: &BTreeSet<BoundaryId>,
) -> io::Result<bool> {
    let around = state::boundaries(rows, state::agent(rows, agent)?.boundary)?;
    Ok(around.iter().any(|(id, _)| boundaries.contains(id)))
}

/// The agents and boundaries of which `boundary` is the nearest one around, from `first` on. Agents
/// that ended are among them until their rows go.
pub(crate) fn members(
    rows: &dyn Rows,
    boundary: BoundaryId,
    first: Place,
) -> impl Iterator<Item = io::Result<Place>> {
    let keys = boundary.rows_from(Section::Member(first));
    let members = walk(rows, &keys.start..&keys.end, |key| {
        if let Key::Boundary(_, Section::Member(member)) = key {
            Some(member)
        } else {
            None
        }
    });
    members.map(|row| row.map(|(member, ())| member))
}

/// The boundaries that an agent made, by the names it has for them.
pub(crate) fn made_by(
    rows: &dyn Rows,
    agent: AgentRef,
) -> impl Iterator<Item = io::Result<(Name, BoundaryId)>> {
    let keys = agent.rows_from(Part::Boundary(Name::default()));
    walk(rows, &keys.start..&keys.end, |key| {
        if let Key::Agent(_, Part::Boundary(name)) = key {
            Some(name)
        } else {
            None
        }
    })
}
