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
use crate::rows::{Rows, read, walk_agent};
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

/// What it takes to run the agent's next step, or None if there is nothing to do, or it is held or in a
/// boundary that is stopped.
/// `time` is the leader's clock.
pub fn next_run(rows: &dyn Rows, agent: AgentRef, time: Time, seed: Seed) -> Result<Option<Run>> {
    let head = state::living(rows, agent)?;
    if !head.is_ready() || !tree::is_running(rows, head.boundary)? {
        return Ok(None);
    }
    let time = read(rows, &Key::Clock)?.map_or(time, |clock: Time| clock.max(time));
    let (turn, step) = head.next_step();
    let mut given = Given {
        code: head.code,
        time,
        seed,
        left: state::left(rows, &head, time)?,
        waits: Vec::new(),
    };
    let mut past = Vec::new();
    let mut waits = Vec::new();
    if let Stage::Open(open) = head.stage {
        given.code = open.code;
        for saved in saved_steps(rows, agent, turn) {
            let (step, saved) = saved?;
            let input = input(
                rows,
                agent,
                (turn, step),
                (saved.given, saved.events),
                waits,
            )?;
            waits = after(&input.waits, saved.deeds);
            past.push((input, saved.digest));
        }
    } else {
        given.waits = open_waits(rows, agent)?;
    }
    let events = state::next_events(rows, agent, &head)?;
    let events = events.into_iter().map(|(_, queued)| queued.event).collect();
    let next = input(rows, agent, (turn, step), (given, events), waits)?;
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
    waits.extend(given.waits.iter().cloned());
    waits.retain(|waiting| !events.iter().any(|event| ends(event, waiting)));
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

fn ends(event: &Event, waiting: &Waiting) -> bool {
    matches!(event, Event::Resolved { wait, .. } if *wait == waiting.wait)
}

/// What is waited for after a step that did this.
fn after(waits: &[Waiting], deeds: Vec<Deed>) -> Vec<Waiting> {
    let mut waits = waits.to_vec();
    for deed in deeds {
        match deed {
            Deed::Waited(waiting) => waits.push(waiting),
            Deed::Cancelled { wait } => waits.retain(|waiting| waiting.wait != wait),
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
