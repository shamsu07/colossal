//! The tree: each agent and boundary is a member of the boundary around it, and goes when that goes.

use std::collections::{BTreeMap, BTreeSet};
use std::iter;

use crate::{
    AgentRef, Boundary, BoundaryId, Door, Due, Key, Life, Name, Part, Place, Row, Section, Stage,
    Task, limits,
};

use super::State;

pub(super) fn check_tree(state: &State) {
    let mut members = BTreeSet::new();
    let mut made: BTreeMap<AgentRef, u32> = BTreeMap::new();
    let mut count_made = |maker: Option<AgentRef>| {
        if let Some(maker) = maker {
            *made.entry(maker).or_default() += 1;
        }
    };
    for (key, row) in state {
        match (key, row) {
            (Key::Agent(agent, Part::Head), Row::Agent(head)) => {
                let place = Place::Agent(*agent);
                members.insert((head.boundary, place));
                count_made(head.maker);
                let is_over = head.stage == Stage::Ended;
                assert!(is_over || depth(state, place) <= limits::DEPTH, "too deep");
            }
            (Key::Boundary(id, Section::Head), Row::Boundary(boundary)) => {
                members.extend(boundary.parent.map(|parent| (parent, Place::Boundary(*id))));
                assert!(depth(state, Place::Boundary(*id)) <= limits::DEPTH);
                count_made(boundary.maker);
                check_ending(state, *id, boundary);
            }
            (Key::Boundary(id, Section::Door(member, door)), _) => {
                check_door(state, Place::Boundary(*id), *member, **door);
            }
            (Key::Agent(agent, Part::Door(member, door)), _) => {
                check_door(state, Place::Agent(*agent), *member, **door);
            }
            (Key::Agent(agent, Part::Boundary(name)), Row::Made(id)) => {
                check_own(state, *agent, name, *id);
            }
            _ => {}
        }
    }
    let found = state.keys().filter_map(|key| match key {
        Key::Boundary(id, Section::Member(member)) => Some((*id, *member)),
        _ => None,
    });
    assert_eq!(found.collect::<BTreeSet<_>>(), members, "11: the members");
    for (key, row) in state {
        if let (Key::Boundary(id, Section::Head), Row::Boundary(boundary)) = (key, row) {
            let inside = members.iter().map(|(around, _)| u64::from(around == id));
            assert_eq!(boundary.members, inside.sum(), "11: members of {id}");
        }
    }
    for (key, row) in state {
        if let (Key::Agent(agent, Part::Head), Row::Agent(head)) = (key, row) {
            let made = made.remove(agent).unwrap_or_default();
            assert_eq!(head.made, made, "11: what {agent} made");
        }
    }
    assert!(made.is_empty(), "11: makers that are gone: {made:?}");
}

pub(super) fn boundary(state: &State, id: BoundaryId) -> &Boundary {
    match state.get(&Key::Boundary(id, Section::Head)) {
        Some(Row::Boundary(boundary)) => boundary,
        other => panic!("11: {id} is {other:?}"),
    }
}

/// Whether an agent went, or is about to go, with a boundary around it.
pub(super) fn is_deleted(state: &State, agent: AgentRef) -> bool {
    let Some(Row::Agent(head)) = state.get(&Key::Agent(agent, Part::Head)) else {
        return true;
    };
    let mut next = Some(head.boundary);
    while let Some(id) = next {
        let around = boundary(state, id);
        if matches!(around.life, Life::Ending { .. }) {
            return true;
        }
        next = around.parent;
    }
    false
}

/// A door is for what is directly inside its place, and found by each that it is for.
fn check_door(state: &State, at: Place, member: Place, door: Door) {
    let mut members = 0;
    for key in door.keys(at) {
        assert!(state.contains_key(&key), "half of {door:?} at {at:?}");
        members += 1;
    }
    let is_inside = around(state, member) == Some(at);
    let is_going = match at {
        Place::Agent(agent) => is_deleted(state, agent) || has_ended(state, agent),
        Place::Boundary(_) => false,
    };
    assert!(
        is_inside || is_going,
        "{door:?} at {at:?}, not for {member:?}"
    );
    assert!(members > 0 && door != Door::Among);
}

fn has_ended(state: &State, agent: AgentRef) -> bool {
    let head = state.get(&Key::Agent(agent, Part::Head));
    !matches!(head, Some(Row::Agent(head)) if head.stage != Stage::Ended)
}

/// What is directly around a place that is there.
pub(super) fn around(state: &State, place: Place) -> Option<Place> {
    let (maker, nearest) = match place {
        Place::Boundary(id) => {
            let head = boundary(state, id);
            (head.maker, head.parent)
        }
        Place::Agent(agent) => match state.get(&Key::Agent(agent, Part::Head)) {
            Some(Row::Agent(head)) => (head.maker, Some(head.boundary)),
            _ => return None,
        },
    };
    let nearest = nearest?;
    match maker {
        Some(maker) if boundary(state, nearest).maker != Some(maker) => Some(Place::Agent(maker)),
        _ => Some(Place::Boundary(nearest)),
    }
}

/// A place and everything around it.
pub fn levels(state: &State, place: Place) -> Vec<Place> {
    iter::successors(Some(place), |place| around(state, *place)).collect()
}

/// The agents whose limits may be why a message waits for room.
pub fn crowded(state: &State) -> BTreeSet<AgentRef> {
    let waiting = state.keys().filter_map(|key| match key {
        Key::Agent(_, Part::Outgoing(to, _)) => Some(Place::Agent(*to)),
        _ => None,
    });
    let waiting = waiting.filter(|to| state.contains_key(&to.head()));
    let around = waiting.flat_map(|to| levels(state, to));
    let limited = around.filter_map(|level| match (level, state.get(&level.head())) {
        (Place::Agent(agent), Some(Row::Agent(head)))
            if head.stage != Stage::Ended && head.budget.limits.bytes < u64::MAX =>
        {
            Some(agent)
        }
        _ => None,
    });
    limited.collect()
}

fn depth(state: &State, place: Place) -> usize {
    levels(state, place).len()
}

fn check_ending(state: &State, id: BoundaryId, boundary: &Boundary) {
    let Life::Ending { .. } = boundary.life else {
        return;
    };
    let mut waits = state.keys().filter(|key| match key {
        Key::Boundary(other, Section::Member(_))
        | Key::Task(Task::Wake(_, Due::Clear(other, _))) => *other == id,
        _ => false,
    });
    assert!(waits.next().is_some(), "11: nothing deletes {id}");
}

fn check_own(state: &State, agent: AgentRef, name: &Name, id: BoundaryId) {
    let head = boundary(state, id);
    assert_eq!(head.maker, Some(agent), "11: {name:?} of {agent}");
    let is_ending = matches!(head.life, Life::Ending { .. });
    assert!(!is_ending, "11: {agent} still knows {name:?}");
}
