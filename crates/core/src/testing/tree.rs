//! The tree: each agent and boundary is a member of the boundary around it, and goes when that goes.

use std::collections::BTreeSet;

use crate::{
    AgentRef, Boundary, BoundaryId, Due, Key, Life, Name, Part, Place, Row, Section, Stage, Task,
    limits,
};

use super::State;

pub(super) fn check_tree(state: &State) {
    let mut members = BTreeSet::new();
    for (key, row) in state {
        match (key, row) {
            (Key::Agent(agent, Part::Head), Row::Agent(head)) => {
                let place = Place::Agent(*agent);
                members.insert((head.boundary, place));
                let is_over = head.stage == Stage::Ended;
                assert!(is_over || depth(state, place) <= limits::DEPTH, "too deep");
            }
            (Key::Boundary(id, Section::Head), Row::Boundary(boundary)) => {
                members.extend(boundary.parent.map(|parent| (parent, Place::Boundary(*id))));
                assert!(depth(state, Place::Boundary(*id)) <= limits::DEPTH);
                check_ending(state, *id, boundary);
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

/// How many boundaries and agents are around a place, itself included.
fn depth(state: &State, place: Place) -> usize {
    let (maker, nearest) = match place {
        Place::Boundary(id) => {
            let head = boundary(state, id);
            (head.maker, head.parent)
        }
        Place::Agent(agent) => match state.get(&Key::Agent(agent, Part::Head)) {
            Some(Row::Agent(head)) => (head.maker, Some(head.boundary)),
            _ => return 0,
        },
    };
    let Some(nearest) = nearest else {
        return 1;
    };
    match maker {
        Some(maker) if boundary(state, nearest).maker != Some(maker) => {
            1 + depth(state, Place::Agent(maker))
        }
        _ => 1 + depth(state, Place::Boundary(nearest)),
    }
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
