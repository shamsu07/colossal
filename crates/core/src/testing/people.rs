//! What someone may do, worked out from the words of `boundaries.md` and nothing else.

use std::iter;

use crate::{
    AgentChange, BoundaryChange, BoundaryId, Caller, Command, Key, Life, Part, Person, Privacy,
    Refusal, Right, Row, Section, Time,
};

use super::State;
use super::tree::boundary;

pub(super) fn check_people(state: &State) {
    for (key, row) in state {
        let (Key::Boundary(id, Section::Head), Row::Boundary(head)) = (key, row) else {
            continue;
        };
        let has_people = state.keys().any(|key| {
            matches!(key, Key::Boundary(home, Section::Person(_) | Section::Look(_)) if home == id)
        });
        if head.maker.is_some() {
            assert!(!has_people, "people in what an agent made");
            assert_eq!(head.privacy, Privacy::Shared, "an agent hides something");
        }
        let is_locked = head.privacy != Privacy::Shared || head.parent.is_none();
        if is_locked && !matches!(head.life, Life::Ending { .. }) {
            let mut people = people(state).filter(|(caller, _)| caller.home == *id);
            let has_all = people.any(|(_, person)| person.rights.len() == Right::ALL.len());
            assert!(has_all, "nobody can do everything in {id}");
        }
    }
}

pub fn people(state: &State) -> impl Iterator<Item = (Caller, &Person)> {
    state.iter().filter_map(|(key, row)| match (key, row) {
        (Key::Boundary(home, Section::Person(number)), Row::Person(person)) => {
            let (home, number) = (*home, *number);
            Some((Caller { home, number }, person))
        }
        _ => None,
    })
}

/// Checks that a command was accepted, or refused for this reason, by the rules for people.
pub fn check_right_of(is_allowed: bool, refusal: Option<Refusal>) {
    match refusal {
        None => assert!(is_allowed, "nobody may do this"),
        Some(Refusal::NoRight(_) | Refusal::Private) => assert!(!is_allowed, "they may"),
        Some(
            Refusal::NoPerson
            | Refusal::NoBoundary
            | Refusal::NoAgent
            | Refusal::Repeated(_)
            | Refusal::RequestReused
            | Refusal::RequestExpired,
        ) => {}
        Some(other) => assert!(is_allowed, "{other} says more than they may know"),
    }
}

/// Whether the rules for people have nothing against this.
pub fn is_allowed(state: &State, caller: Caller, command: &Command, now: Time) -> bool {
    let person = |caller| people(state).find(|(it, _)| *it == caller);
    let has = |right| person(caller).is_some_and(|(_, it)| it.rights.contains(&right));
    let has_all_of = |other: &Person| other.rights.iter().all(|right| has(*right));
    let reaches = |right, place| has(right) && reaches(state, caller, right, place, now);
    let inside = |id: &BoundaryId| Some(*id);
    let outside = |id: &BoundaryId| match state.get(&Key::Boundary(*id, Section::Head)) {
        Some(Row::Boundary(boundary)) => Some(boundary.parent.unwrap_or(*id)),
        _ => None,
    };
    let of = |agent| match state.get(&Key::Agent(agent, Part::Head)) {
        Some(Row::Agent(head)) => Some(head.boundary),
        _ => None,
    };
    match command {
        Command::Begin { .. } => true,
        Command::Message { boundary, .. } | Command::MakeAgent { boundary, .. } => {
            reaches(Right::Write, inside(boundary))
        }
        Command::Answer { question, .. } => reaches(Right::Write, of(question.agent)),
        Command::Look { boundary } => reaches(Right::Read, outside(boundary)),
        Command::MakeBoundary { parent: id, .. }
        | Command::PutProgram { boundary: id, .. }
        | Command::UseVersion { boundary: id, .. }
        | Command::TakeProgram { boundary: id, .. }
        | Command::RemoveProgram { boundary: id, .. } => reaches(Right::Build, inside(id)),
        Command::PutTool { boundary, .. } | Command::RemoveTool { boundary, .. } => {
            reaches(Right::Rule, inside(boundary))
        }
        Command::AddPerson { boundary, person } => {
            reaches(Right::Rule, inside(boundary)) && has_all_of(person)
        }
        Command::RemovePerson { person: other } => {
            let is_less = person(*other).is_none_or(|(_, person)| has_all_of(person));
            reaches(Right::Rule, inside(&other.home)) && is_less
        }
        Command::Decide(decision) => reaches(Right::Operate, of(decision.call.agent)),
        Command::Settle { attempt, .. } => reaches(Right::Operate, of(attempt.call.agent)),
        Command::Agent { agent, change } => match change {
            AgentChange::Hold | AgentChange::Resume | AgentChange::EndTurn(_) => {
                reaches(Right::Operate, of(*agent))
            }
            AgentChange::Program(_) | AgentChange::End => reaches(Right::Build, of(*agent)),
            AgentChange::Limit(_) => reaches(Right::Rule, of(*agent)),
        },
        Command::Boundary { id, change } => match change {
            BoundaryChange::Pause | BoundaryChange::Resume => reaches(Right::Operate, outside(id)),
            BoundaryChange::Delete => reaches(Right::Build, outside(id)),
            BoundaryChange::Limit(_)
            | BoundaryChange::Entrust(_)
            | BoundaryChange::OwnTools(_)
            | BoundaryChange::Hand(_)
            | BoundaryChange::TakeBack(_) => reaches(Right::Rule, outside(id)),
            BoundaryChange::Lock { .. }
            | BoundaryChange::Accept { .. }
            | BoundaryChange::Show
            | BoundaryChange::Hide
            | BoundaryChange::PutToolKey { .. }
            | BoundaryChange::RemoveToolKey(_) => reaches(Right::Rule, inside(id)),
        },
    }
}

/// Lists the boundaries around a place, and looks at each wall between it and where they live.
fn reaches(
    state: &State,
    caller: Caller,
    right: Right,
    place: Option<BoundaryId>,
    now: Time,
) -> bool {
    let place = place.filter(|id| state.contains_key(&Key::Boundary(*id, Section::Head)));
    let around: Vec<_> = iter::successors(place, |id| boundary(state, *id).parent).collect();
    let Some(home) = around.iter().position(|id| *id == caller.home) else {
        return false;
    };
    let looks = |id| match state.get(&Key::Boundary(id, Section::Look(caller))) {
        Some(Row::Look(look)) => look.until > now,
        _ => false,
    };
    around[..home]
        .iter()
        .all(|id| match boundary(state, *id).privacy {
            Privacy::Shared => true,
            Privacy::Shown => right == Right::Read && looks(*id),
            Privacy::Private => false,
        })
}

/// Someone who may do this, if anybody may. The first person comes before all others.
pub fn who_may(state: &State, command: &Command, now: Time) -> Option<Caller> {
    let mut people = people(state).map(|(caller, _)| caller);
    people.find(|caller| is_allowed(state, *caller, command, now))
}
