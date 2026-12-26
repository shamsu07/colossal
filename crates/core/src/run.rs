//! What a step is given, now or when its turn runs again.
//!
//! A turn has no memory of its own. To go on, a fresh copy of its code gets the inputs of all its
//! steps so far, each exactly as it was, and then the next one.

use std::io;

use crate::agent::{Given, SavedStep, Stage, Waiting};
use crate::call::Wait;
use crate::error::Result;
use crate::event::Event;
use crate::ids::{AgentRef, Digest, EffectId, Name, Seed, StepNumber, Time, TurnNumber};
use crate::key::{Key, Part};
use crate::program::{is_outdated, next_code};
use crate::rows::{Rows, read, walk_agent};
use crate::state::{self, Listing};
use crate::tree;

/// What an agent does next.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Next<T> {
    /// Nothing for now: there is nothing to do, or it is held or in a boundary that is stopped.
    Nothing,
    Step(T),
    /// Its open turn can't go on, because the version that it runs is gone. The leader says so with
    /// [`StuckCause::Outdated`].
    ///
    /// [`StuckCause::Outdated`]: crate::StuckCause::Outdated
    Outdated(TurnNumber, StepNumber),
}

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
    /// Only with the first step of a turn. After that the code knows what it wrote itself.
    pub start: Option<Start>,
}

/// The named state as a turn finds it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Start {
    pub values: Listing<Vec<u8>>,
    /// With their lengths.
    pub lists: Listing<u64>,
}

/// What the agent's next step is given. `time` is the leader's clock.
///
/// It takes as long for the last step of a long turn as for the first.
pub fn next_input(rows: &dyn Rows, agent: AgentRef, time: Time, seed: Seed) -> Result<Next<Input>> {
    let head = state::living(rows, agent)?;
    if !head.is_ready() || !tree::is_running(rows, head.boundary)? {
        return Ok(Next::Nothing);
    }
    let (turn, step) = head.next_step();
    if is_outdated(rows, &head)? {
        return Ok(Next::Outdated(turn, step));
    }
    let time = read(rows, &Key::Clock)?.map_or(time, |clock: Time| clock.max(time));
    let waits = match head.stage {
        Stage::Open(_) => Vec::new(),
        Stage::Idle | Stage::Ended => open_waits(rows, agent)?,
    };
    let given = Given {
        code: next_code(rows, &head)?,
        time,
        seed,
        left: state::left(rows, &head, time)?,
        waits,
    };
    let events = state::next_events(rows, agent, &head)?;
    let events = events.into_iter().map(|(_, queued)| queued.event).collect();
    let input = input(rows, agent, (turn, step), (given, events))?;
    Ok(Next::Step(input))
}

/// The same with all steps of the open turn, for a worker that doesn't have the turn in its memory.
pub fn next_run(rows: &dyn Rows, agent: AgentRef, time: Time, seed: Seed) -> Result<Next<Run>> {
    let next = match next_input(rows, agent, time, seed)? {
        Next::Nothing => return Ok(Next::Nothing),
        Next::Step(next) => next,
        Next::Outdated(turn, step) => return Ok(Next::Outdated(turn, step)),
    };
    let past = saved_steps(rows, agent, next.turn).map(|saved| {
        let (step, saved) = saved?;
        let given = (saved.given, saved.events);
        Ok((input(rows, agent, (next.turn, step), given)?, saved.digest))
    });
    let past = past.collect::<io::Result<_>>()?;
    Ok(Next::Step(Run { past, next }))
}

fn input(
    rows: &dyn Rows,
    agent: AgentRef,
    (turn, step): (TurnNumber, StepNumber),
    (given, events): (Given, Vec<Event>),
) -> io::Result<Input> {
    let start = if step == StepNumber(1) {
        let values = state::values(rows, agent)?;
        let lists = state::lists(rows, agent)?;
        Some(Start { values, lists })
    } else {
        None
    };
    Ok(Input {
        agent,
        turn,
        step,
        given,
        events,
        start,
    })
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
