//! What a step is given, now or when its turn runs again.
//!
//! A turn has no memory of its own. To go on, a fresh copy of its code gets the inputs of all its
//! steps so far, each exactly as it was, and then the next one.

use std::io;

use crate::agent::{Deed, Given, SavedStep, Stage, Waiting};
use crate::call::Wait;
use crate::error::Result;
use crate::event::Event;
use crate::ids::{AgentRef, Digest, EffectId, Name, Seed, StepNumber, Time, TurnNumber};
use crate::key::{Key, Part};
use crate::rows::{Rows, read, read_known, walk_agent};
use crate::state::{self, Listing};
use crate::tree;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Run {
    /// The steps so far, with the hash of what each asked for.
    pub past: Vec<(Input, Digest)>,
    pub next: Input,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Input {
    pub agent: AgentRef,
    pub turn: TurnNumber,
    pub step: StepNumber,
    /// Belongs into the step's record as it is.
    pub given: Given,
    pub events: Vec<Event>,
    pub values: Listing<Vec<u8>>,
    /// With their lengths.
    pub lists: Listing<u64>,
    /// What the agent waits for and hasn't been given the end of.
    pub waits: Vec<Waiting>,
}

/// What the agent's next step is given, or None if there is nothing to do, or the agent is held or in
/// a boundary that is stopped. `time` is the leader's clock.
///
/// It takes as long for the last step of a long turn as for the first.
pub fn next_input(
    rows: &dyn Rows,
    agent: AgentRef,
    time: Time,
    seed: Seed,
) -> Result<Option<Input>> {
    let head = state::living(rows, agent)?;
    if !head.is_ready() || !tree::is_running(rows, head.boundary)? {
        return Ok(None);
    }
    let time = read(rows, &Key::Clock)?.map_or(time, |clock: Time| clock.max(time));
    let (turn, step) = head.next_step();
    let waits = match head.stage {
        Stage::Open(_) => Vec::new(),
        Stage::Idle | Stage::Ended => open_waits(rows, agent)?,
    };
    let given = Given {
        code: head.next_code(),
        time,
        seed,
        left: state::left(rows, &head, time)?,
        waits,
    };
    let waits = waits_before(rows, agent, step, &given)?;
    let events = state::next_events(rows, agent, &head)?;
    let events = events.into_iter().map(|(_, queued)| queued.event).collect();
    Ok(Some(input(
        rows,
        agent,
        (turn, step),
        (given, events),
        waits,
    )?))
}

/// The same with all steps of the open turn, for a worker that doesn't have the turn in its memory.
pub fn next_run(rows: &dyn Rows, agent: AgentRef, time: Time, seed: Seed) -> Result<Option<Run>> {
    let Some(next) = next_input(rows, agent, time, seed)? else {
        return Ok(None);
    };
    let mut past = Vec::new();
    let mut waits = next.given.waits.clone();
    for saved in saved_steps(rows, agent, next.turn) {
        let (step, saved) = saved?;
        if past.is_empty() {
            waits.clone_from(&saved.given.waits);
        }
        let given = (saved.given, saved.events);
        let input = input(rows, agent, (next.turn, step), given, waits)?;
        waits = waits_after(input.waits.clone(), &saved.deeds);
        past.push((input, saved.digest));
    }
    Ok(Some(Run { past, next }))
}

/// The input of a step that began with these waits, before its events ended some of them.
fn input(
    rows: &dyn Rows,
    agent: AgentRef,
    (turn, step): (TurnNumber, StepNumber),
    (given, events): (Given, Vec<Event>),
    mut waits: Vec<Waiting>,
) -> io::Result<Input> {
    end_waits(&mut waits, &events);
    Ok(Input {
        agent,
        turn,
        step,
        events,
        values: state::values(rows, agent, step)?,
        lists: state::lists(rows, agent, step)?,
        waits,
        given,
    })
}

/// What the code waits for when it begins this step.
pub(crate) fn waits_before(
    rows: &dyn Rows,
    agent: AgentRef,
    step: StepNumber,
    given: &Given,
) -> io::Result<Vec<Waiting>> {
    if step == StepNumber(1) {
        return Ok(given.waits.clone());
    }
    read_known(rows, &Key::Agent(agent, Part::Waits))
}

/// Takes away the waits that these events end.
pub(crate) fn end_waits(waits: &mut Vec<Waiting>, events: &[Event]) {
    let ends = |event: &Event, waiting: &Waiting| matches!(event, Event::Resolved { wait, .. } if *wait == waiting.wait);
    waits.retain(|waiting| !events.iter().any(|event| ends(event, waiting)));
}

/// What the code waits for after a step that began with these waits and did this.
pub(crate) fn waits_after(mut waits: Vec<Waiting>, deeds: &[Deed]) -> Vec<Waiting> {
    for deed in deeds {
        match deed {
            Deed::Waited(waiting) => waits.push(waiting.clone()),
            Deed::Cancelled { wait } => waits.retain(|waiting| waiting.wait != *wait),
            Deed::Sent { .. }
            | Deed::Made { .. }
            | Deed::Ended { .. }
            | Deed::MadeBoundary { .. }
            | Deed::DeletedBoundary { .. }
            | Deed::TurnedLock => {}
        }
    }
    waits
}

fn saved_steps(
    rows: &dyn Rows,
    agent: AgentRef,
    turn: TurnNumber,
) -> impl Iterator<Item = io::Result<(StepNumber, SavedStep)>> {
    walk_agent(rows, agent.rows(Part::steps(turn)), |part| {
        if let Part::Step(_, step) = part {
            Some(step)
        } else {
            None
        }
    })
}

fn open_waits(rows: &dyn Rows, agent: AgentRef) -> io::Result<Vec<Waiting>> {
    let parts = Part::Wait(EffectId::FIRST)..Part::Tag(Name::default());
    let waits = walk_agent(rows, agent.rows(parts), |part| {
        if let Part::Wait(wait) = part {
            Some(wait)
        } else {
            None
        }
    });
    waits
        .map(|row| row.map(|(wait, Wait { tag, .. })| Waiting { wait, tag }))
        .collect()
}
