//! The tree of boundaries and agents: what is inside what.
//!
//! An agent is a boundary too. What it makes is inside it, and so a helper is either directly inside
//! its maker or in a boundary that its maker made there.

use std::io;

use crate::agent::Agent;
use crate::boundary::{Boundary, Life};
use crate::ids::{AgentRef, BoundaryId, Name, Place};
use crate::key::{Key, Part, Section};
use crate::rows::{Rows, read, read_known, walk};
use crate::state;

/// What is directly around `place`, or None for the outermost boundary.
pub(crate) fn around(rows: &dyn Rows, place: Place) -> io::Result<Option<Place>> {
    let (maker, boundary) = match place {
        Place::Boundary(id) => {
            let head = boundary(rows, id)?;
            (head.maker, head.parent)
        }
        Place::Agent(agent) => {
            let head = state::agent(rows, agent)?;
            (head.maker, Some(head.boundary))
        }
    };
    let (Some(maker), Some(id)) = (maker, boundary) else {
        return Ok(boundary.map(Place::Boundary));
    };
    let is_in_boundary = self::boundary(rows, id)?.maker == Some(maker);
    // An agent's rows may go before those of what it made.
    if is_in_boundary || read::<Agent>(rows, &Key::Agent(maker, Part::Head))?.is_none() {
        return Ok(Some(Place::Boundary(id)));
    }
    Ok(Some(Place::Agent(maker)))
}

/// `place` and everything around it, the innermost first.
pub(crate) fn path(rows: &dyn Rows, place: Place) -> io::Result<Vec<Place>> {
    let mut path = vec![place];
    let mut next = around(rows, place)?;
    while let Some(place) = next {
        path.push(place);
        next = around(rows, place)?;
    }
    Ok(path)
}

/// A boundary that others say is there.
pub(crate) fn boundary(rows: &dyn Rows, id: BoundaryId) -> io::Result<Boundary> {
    read_known(rows, &Key::Boundary(id, Section::Head))
}

/// Whether agents in `boundary` take steps and make calls. One boundary that is paused or being
/// deleted stops everything inside.
pub(crate) fn is_running(rows: &dyn Rows, boundary: BoundaryId) -> io::Result<bool> {
    let levels = state::levels(rows, boundary)?;
    Ok(levels.iter().all(|(_, it)| it.life == Life::Running))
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
