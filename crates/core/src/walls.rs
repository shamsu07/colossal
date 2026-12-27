//! The walls: which agent may write to which (`docs/design/boundaries.md`).
//!
//! Every boundary has a wall with two locks. The outer one is a door in the place around it, and the
//! inner one a door in the boundary itself, so a door belongs to whoever runs the place that it is
//! in. An agent is a boundary too: what it made is inside it, and may leave only through its doors.

use std::io;

use serde::{Deserialize, Serialize};

use crate::ids::{AgentRef, BoundaryId, Place};
use crate::key::{Key, Part, Section};
use crate::rows::Rows;
use crate::state;
use crate::tree;

/// All are shut at first.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum Lock {
    #[default]
    Shut,
    Open,
}

/// What can be opened in a place. Those that it is for are directly inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Door {
    /// Between all that are inside, now and later.
    Among,
    /// From one of them to another, and not back.
    Between { from: Place, to: Place },
    /// Out of the place, for this one.
    Out(Place),
    /// Into the place, to this one, for all that passed the walls further out.
    In(Place),
    /// The same for what comes out of `from` alone, or from it if it is an agent. `from` is directly
    /// inside the innermost place around both sender and receiver, or is that place.
    InFrom { from: Place, to: Place },
}

/// The first wall on the way that doesn't let a message pass: this door is shut in this place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Wall {
    pub at: Place,
    pub door: Door,
}

/// The wall that doesn't let one agent write to another, or None if it may.
///
/// The way leads out of everything around the sender, up to what is around both, and in again. An
/// agent and those that it made always hear each other.
pub fn wall_between(rows: &dyn Rows, from: AgentRef, to: AgentRef) -> io::Result<Option<Wall>> {
    let is_near = from == to
        || state::agent(rows, from)?.maker == Some(to)
        || state::agent(rows, to)?.maker == Some(from);
    if is_near {
        return Ok(None);
    }
    let places = |agent| -> io::Result<Vec<Place>> {
        let levels = tree::levels(rows, Place::Agent(agent))?;
        Ok(levels.into_iter().map(|(level, _)| level).collect())
    };
    let (mut out, mut into) = (places(from)?, places(to)?);
    let mut shared = Place::Boundary(BoundaryId::OUTERMOST);
    while let (Some(one), Some(other)) = (out.last(), into.last())
        && one == other
    {
        shared = *one;
        out.pop();
        into.pop();
    }
    let ways_out = out.windows(2).map(|pair| (pair[1], Door::Out(pair[0])));
    let across = match (out.last(), into.last()) {
        (Some(from), Some(to)) => Some((
            shared,
            Door::Between {
                from: *from,
                to: *to,
            },
        )),
        // One of the two is around the other.
        (_, _) => None,
    };
    let from = *out.last().unwrap_or(&shared);
    let ways_in = into.windows(2).rev();
    let ways_in = ways_in.map(|pair| (pair[1], Door::InFrom { from, to: pair[0] }));
    for (at, door) in ways_out.chain(across).chain(ways_in) {
        if !is_open(rows, at, door)? {
            return Ok(Some(Wall { at, door }));
        }
    }
    Ok(None)
}

/// Whether something passes this door. A wider one that is open does as well.
fn is_open(rows: &dyn Rows, at: Place, door: Door) -> io::Result<bool> {
    let has = |door: Door| match door.keys(at).next() {
        Some(key) => Ok(rows.get(&key)?.is_some()),
        None => Ok(false),
    };
    match door {
        Door::Among => is_among_open(rows, at),
        Door::Between { .. } => Ok(has(door)? || is_among_open(rows, at)?),
        Door::Out(_) | Door::In(_) => has(door),
        Door::InFrom { to, .. } => Ok(has(Door::In(to))? || has(door)?),
    }
}

fn is_among_open(rows: &dyn Rows, at: Place) -> io::Result<bool> {
    let lock = match at {
        Place::Boundary(id) => tree::boundary(rows, id)?.among,
        Place::Agent(agent) => state::agent(rows, agent)?.among,
    };
    Ok(lock == Lock::Open)
}

impl Door {
    /// Those that it is for. It goes when one of them does.
    pub(crate) fn members(self) -> impl Iterator<Item = Place> {
        let members = match self {
            Self::Among => [None, None],
            Self::Between { from, to } => [Some(from), Some(to)],
            Self::Out(member) | Self::In(member) | Self::InFrom { to: member, .. } => {
                [Some(member), None]
            }
        };
        members.into_iter().flatten()
    }

    /// Its rows while it is open: one with each member, so that both find it. [`Self::Among`] has
    /// none, and is in the head of its place.
    pub(crate) fn keys(self, at: Place) -> impl Iterator<Item = Key> {
        self.members().map(move |member| match at {
            Place::Boundary(id) => Key::Boundary(id, Section::Door(member, Box::new(self))),
            Place::Agent(agent) => Key::Agent(agent, Part::Door(member, Box::new(self))),
        })
    }
}
