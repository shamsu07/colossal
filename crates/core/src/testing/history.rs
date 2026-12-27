//! What a record may do to events and to named state, by what was before it.

use std::collections::BTreeMap;

use crate::{
    AgentRef, Body, EffectId, Event, Key, Message, Outcome, Part, Record, Row, Stage, StepNumber,
    StepResult, TurnNumber,
};

use super::State;

/// How each event was used up.
#[derive(Clone, Debug, Default, Hash)]
pub struct History {
    used: BTreeMap<(AgentRef, EventId), Used>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum EventId {
    Message(Vec<u8>),
    Wait(EffectId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Used {
    Done,
    Aside,
}

impl History {
    /// Notes which events were used up by the record that changed `before`.
    pub fn note(&mut self, before: &State, after: &State) {
        check_kept(before, after);
        let was = events(before);
        let is = events(after);
        for ((agent, event), place) in &is {
            let from = was.get(&(*agent, event.clone()));
            assert!(
                from.is_some() || !self.used.contains_key(&(*agent, event.clone())),
                "2: {event:?} came again"
            );
            if *place == Place::Aside && from != Some(&Place::Aside) {
                let twice = self.used.insert((*agent, event.clone()), Used::Aside);
                assert_eq!(twice, None, "2: {event:?} was used before");
            }
        }
        for ((agent, event), place) in was {
            if is.contains_key(&(agent, event.clone())) || place == Place::Aside {
                continue;
            }
            let head = after.get(&Key::Agent(agent, Part::Head));
            if matches!(head, Some(Row::Agent(head)) if head.stage != Stage::Ended) {
                let twice = self.used.insert((agent, event.clone()), Used::Done);
                assert_eq!(twice, None, "2: {event:?} was used before");
            }
        }
    }
}

/// Only a turn that is done, or a cleaning up after it, changes named state.
pub fn check_named_state(before: &State, after: &State, record: &Record) {
    let may_change = match record {
        Record::Step(step) => matches!(step.result, StepResult::Done { .. }),
        Record::Tick => true,
        _ => false,
    };
    let failed = |state: &State| {
        state
            .keys()
            .filter(|key| matches!(key, Key::Agent(_, Part::Failure(_))))
            .count()
    };
    if !may_change || failed(before) < failed(after) {
        assert_eq!(named(before), named(after), "3: {record:?} wrote");
    }
}

/// As long as an open turn's next step is the same, so is what its record may be packed against.
fn check_kept(before: &State, after: &State) {
    let after = kept(after);
    for (step, rows) in kept(before) {
        let Some(now) = after.get(&step) else {
            continue;
        };
        assert!(
            now.starts_with(&rows),
            "16: {step:?} had {rows:?}, not {now:?}"
        );
    }
}

type NextStep = (AgentRef, TurnNumber, StepNumber);

/// By the next steps of open turns, the rows of the turn: its longest request, its steps, and at
/// last its events.
fn kept(state: &State) -> BTreeMap<NextStep, Vec<(&Key, &Row)>> {
    let mut kept = BTreeMap::new();
    for (key, row) in state {
        let (Key::Agent(agent, Part::Head), Row::Agent(head)) = (key, row) else {
            continue;
        };
        let Stage::Open(turn) = head.stage else {
            continue;
        };
        let part = |part| Key::Agent(*agent, part);
        let next = head.turn.next();
        let steps =
            part(Part::Step(head.turn, StepNumber(0)))..part(Part::Step(next, StepNumber(0)));
        let events = part(Part::Event(head.turn, 0))..part(Part::Event(next, 0));
        let request = turn.longest.map(|it| part(Part::Request(it.call)));
        let request = request.and_then(|request| state.get_key_value(&request));
        let rows = request.into_iter();
        let rows = rows.chain(state.range(steps)).chain(state.range(events));
        let (turn, step) = head.next_step();
        kept.insert((*agent, turn, step), rows.collect());
    }
    kept
}

/// Where an event is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Queued,
    InTurn,
    Aside,
}

fn events(state: &State) -> BTreeMap<(AgentRef, EventId), Place> {
    let mut events = BTreeMap::new();
    for (key, row) in state {
        let Key::Agent(agent, part) = key else {
            continue;
        };
        let (found, place): (Vec<&Event>, _) = match (part, row) {
            (_, Row::Queued(queued)) => (vec![&queued.event], Place::Queued),
            (Part::Step(turn, _), Row::Step(step)) => {
                let is_aside = state.contains_key(&Key::Agent(*agent, Part::Failure(*turn)));
                let place = if is_aside {
                    Place::Aside
                } else {
                    Place::InTurn
                };
                (step.events.iter().collect(), place)
            }
            (_, Row::Failure(failure)) => (failure.events.iter().collect(), Place::Aside),
            _ => continue,
        };
        for event in found {
            if let Some(event) = event_id(event) {
                let twice = events.insert((*agent, event.clone()), place);
                assert_eq!(twice, None, "2: {event:?} is there twice");
            }
        }
    }
    events
}

fn event_id(event: &Event) -> Option<EventId> {
    match event {
        Event::Message(message)
        | Event::Resolved {
            outcome: Outcome::Received(message),
            ..
        } => text(message).map(EventId::Message),
        Event::Resolved { wait, .. } => Some(EventId::Wait(*wait)),
        Event::Returned { .. } => None,
    }
}

fn text(message: &Message) -> Option<Vec<u8>> {
    match &message.body {
        Body::Text(text) => Some(text.clone()),
        Body::HelperFailed(_) => None,
    }
}

/// Everything in the state that code has named and other turns can see.
fn named(state: &State) -> BTreeMap<&Key, &Row> {
    let mut named = BTreeMap::new();
    for (key, row) in state {
        let Key::Agent(agent, part) = key else {
            continue;
        };
        let is_named = match part {
            Part::Value(_) | Part::List(_) => true,
            Part::Item(list, number) => {
                let saved = state.get(&Key::Agent(*agent, Part::List(list.clone())));
                matches!(saved, Some(Row::Span(span)) if (span.start..span.end).contains(number))
            }
            _ => false,
        };
        if is_named {
            named.insert(key, row);
        }
    }
    named
}
