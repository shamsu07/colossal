//! Whom an agent can write to, worked out by carrying a message through every door that is open.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::slice;

use crate::{
    AgentRef, Door, Effect, Event, Key, Lock, Message, Outcome, Part, Place, Record, Row, Section,
    Sender, Stage, StepResult,
};

use super::State;
use super::tree::around;

type Doors = BTreeSet<(Place, Door)>;

/// Everyone that an agent may write to now, and itself.
pub fn reached(state: &State, from: AgentRef) -> BTreeSet<AgentRef> {
    Carrier::new(state, doors(state)).carry(from)
}

/// Checks that the messages which a record brought had an open door at every wall.
pub fn check_arrivals(before: &State, after: &State, record: &Record) {
    let known: HashSet<_> = letters(before).collect();
    let new: Vec<_> = letters(after)
        .filter(|letter| !known.contains(letter))
        .collect();
    // Of a door that one step opens and shuts again there is no trace.
    if new.is_empty() || shuts_a_door(record) {
        return;
    }
    let mut open = doors(before);
    open.extend(doors(after));
    let carrier = Carrier::new(after, open);
    for (receiver, sender, _) in new {
        let is_open = carrier.carry(sender).contains(&receiver);
        assert!(is_open, "12: {sender} wrote to {receiver} through a wall");
    }
}

struct Carrier<'a> {
    state: &'a State,
    doors: Doors,
    /// What is directly inside each place.
    inside: BTreeMap<Place, Vec<Place>>,
}

impl<'a> Carrier<'a> {
    fn new(state: &'a State, doors: Doors) -> Self {
        let mut inside: BTreeMap<Place, Vec<Place>> = BTreeMap::new();
        for key in state.keys() {
            let place = match key {
                Key::Boundary(id, Section::Head) => Place::Boundary(*id),
                Key::Agent(agent, Part::Head) => Place::Agent(*agent),
                _ => continue,
            };
            if let Some(around) = around(state, place) {
                inside.entry(around).or_default().push(place);
            }
        }
        Self {
            state,
            doors,
            inside,
        }
    }

    fn carry(&self, from: AgentRef) -> BTreeSet<AgentRef> {
        let mut found = self.family(from);
        let mut member = Place::Agent(from);
        for own in self.inside(member) {
            self.enter(own, member, &mut found);
        }
        while let Some(place) = around(self.state, member) {
            if let Place::Agent(agent) = place {
                found.insert(agent);
            }
            for to in self.inside(place) {
                let way = Door::Between { from: member, to };
                if to != member && (self.has(place, way) || self.has(place, Door::Among)) {
                    self.enter(to, member, &mut found);
                }
            }
            if !self.has(place, Door::Out(member)) {
                break;
            }
            member = place;
        }
        found
    }

    /// The message arrives at a place, and goes on to all inside that are open to where it is from.
    fn enter(&self, place: Place, from: Place, found: &mut BTreeSet<AgentRef>) {
        if let Place::Agent(agent) = place {
            found.insert(agent);
        }
        for to in self.inside(place) {
            if self.has(place, Door::In(to)) || self.has(place, Door::InFrom { from, to }) {
                self.enter(to, from, found);
            }
        }
    }

    /// Itself, whoever made it, and those that it made.
    fn family(&self, of: AgentRef) -> BTreeSet<AgentRef> {
        let heads = self.state.iter().filter_map(|(key, row)| match (key, row) {
            (Key::Agent(agent, Part::Head), Row::Agent(head)) => Some((*agent, head.maker)),
            _ => None,
        });
        let made: Vec<_> = heads.collect();
        let own = made.iter().filter(|(agent, _)| *agent == of);
        let makers = own.filter_map(|(_, maker)| *maker);
        let helpers = made.iter().filter(|(_, maker)| *maker == Some(of));
        let helpers = helpers.map(|(helper, _)| *helper);
        makers.chain(helpers).chain([of]).collect()
    }

    fn inside(&self, place: Place) -> Vec<Place> {
        self.inside.get(&place).cloned().unwrap_or_default()
    }

    fn has(&self, at: Place, door: Door) -> bool {
        self.doors.contains(&(at, door))
    }
}

fn doors(state: &State) -> Doors {
    let doors = state.iter().filter_map(|(key, row)| match (key, row) {
        (Key::Boundary(id, Section::Door(_, door)), _) => Some((Place::Boundary(*id), **door)),
        (Key::Agent(agent, Part::Door(_, door)), _) => Some((Place::Agent(*agent), **door)),
        (Key::Boundary(id, Section::Head), Row::Boundary(head)) if head.among == Lock::Open => {
            Some((Place::Boundary(*id), Door::Among))
        }
        (Key::Agent(agent, Part::Head), Row::Agent(head)) if head.among == Lock::Open => {
            Some((Place::Agent(*agent), Door::Among))
        }
        _ => None,
    });
    doors.collect()
}

/// The messages between agents that living ones have, with the receiver and the sender.
fn letters(state: &State) -> impl Iterator<Item = (AgentRef, AgentRef, &Message)> {
    let is_living = |agent| {
        let head = state.get(&Key::Agent(agent, Part::Head));
        matches!(head, Some(Row::Agent(head)) if head.stage != Stage::Ended)
    };
    let events = state.iter().flat_map(|(key, row)| {
        let events = match row {
            Row::Queued(queued) => slice::from_ref(&queued.event),
            Row::Step(step) => &step.events,
            Row::Failure(failure) => &failure.events,
            _ => &[],
        };
        events.iter().map(move |event| (key, event))
    });
    events.filter_map(move |(key, event)| {
        let (
            Key::Agent(receiver, _),
            Event::Message(message)
            | Event::Resolved {
                outcome: Outcome::Received(message),
                ..
            },
        ) = (key, event)
        else {
            return None;
        };
        match message.from.sender() {
            Sender::Agent(sender) if is_living(*receiver) => Some((*receiver, sender, message)),
            Sender::Agent(_) | Sender::Outside(_) => None,
        }
    })
}

fn shuts_a_door(record: &Record) -> bool {
    let Record::Step(step) = record else {
        return false;
    };
    let (StepResult::Open(effects) | StepResult::Done { effects, .. }) = &step.result else {
        return false;
    };
    let is_shutting = |effect: &Effect| {
        matches!(
            effect,
            Effect::Lock {
                lock: Lock::Shut,
                ..
            }
        )
    };
    effects.iter().any(is_shutting)
}
