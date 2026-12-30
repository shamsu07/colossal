//! Turns: running one while its program stays in memory, or thrown away at every wait and run again from
//! what was saved.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::Result;
use crate::program::{Engine, Input, Output, Program, Start, State};
use crate::protocol::{Beginning, Event, Outcome, Status};
use crate::world::World;

/// More events than this mean a turn that never ends.
const MOST_EVENTS: usize = 1_000;

/// An event of the turn and what the step that took it came to.
#[derive(Clone, Debug)]
pub(crate) struct Saved {
    pub(crate) input: Input,
    pub(crate) output: Output,
}

/// What becomes of the program while it waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Waiting {
    InMemory,
    ThrownAway,
}

#[derive(Clone, Debug)]
pub(crate) struct Turn {
    pub(crate) saved: Vec<Saved>,
    pub(crate) status: Status,
    /// The most calls that were open at once.
    pub(crate) most_open: usize,
    /// The hash of the program's memory after the last step.
    pub(crate) memory: [u8; 32],
}

/// A step that didn't come to the same when it ran again.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Difference {
    pub(crate) step: usize,
    pub(crate) was: String,
    pub(crate) is: String,
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let same = self
            .was
            .bytes()
            .zip(self.is.bytes())
            .take_while(|(was, is)| was == is)
            .count();
        let around = |text: &str| {
            let part = &text.as_bytes()[same.saturating_sub(80).min(text.len())..];
            String::from_utf8_lossy(&part[..part.len().min(200)]).into_owned()
        };
        let (was, is) = (around(&self.was), around(&self.is));
        write!(
            f,
            "step {} differs at byte {same}\n  was {was}\n  is  {is}",
            self.step
        )
    }
}

impl std::error::Error for Difference {}

/// What every program of a turn begins from.
#[derive(Clone, Copy)]
pub(crate) struct Origin<'a> {
    pub(crate) engine: &'a Engine,
    pub(crate) start: &'a Start,
    pub(crate) state: &'a State,
    /// What the engine is told of the state.
    pub(crate) told: &'a Beginning,
}

impl Origin<'_> {
    pub(crate) fn program(self) -> Result<Program> {
        self.engine.run(self.start, self.state.clone())
    }
}

/// Runs a turn to its end.
pub(crate) fn run(
    origin: Origin<'_>,
    message: Event,
    world: &mut World,
    waiting: Waiting,
) -> Result<Turn> {
    let mut program = origin.program()?;
    let mut saved: Vec<Saved> = Vec::new();
    let mut event = message;
    let mut most_open = 0;
    loop {
        if waiting == Waiting::ThrownAway && !saved.is_empty() {
            program = origin.program()?;
            run_again(&mut program, &saved)?.map_or(Ok(()), Err)?;
        }
        let input = world.input(saved.is_empty().then_some(origin.told), &event)?;
        let output = program.step(&input)?;
        let outcome: Outcome = serde_json::from_str(&output.outcome)?;
        saved.push(Saved { input, output });
        if !matches!(outcome.status, Status::Open) {
            return Ok(Turn {
                saved,
                status: outcome.status,
                most_open,
                memory: Sha256::digest(program.memory()).into(),
            });
        }
        world.take(outcome.effects)?;
        most_open = most_open.max(world.open());
        event = world.next().ok_or("the turn waits for nothing")?;
        if saved.len() == MOST_EVENTS {
            return Err("the turn doesn't end".into());
        }
    }
}

/// Hands the saved events to a fresh program, one by one, and compares what each step comes to.
pub(crate) fn run_again(program: &mut Program, saved: &[Saved]) -> Result<Option<Difference>> {
    for (step, Saved { input, output }) in saved.iter().enumerate() {
        let is = program.step(input)?;
        if is != *output {
            let (was, is) = (format!("{output:?}"), format!("{is:?}"));
            return Ok(Some(Difference { step, was, is }));
        }
    }
    Ok(None)
}

/// Compares two runs of the same turn: every event, every request and effect, and how it ended.
pub(crate) fn compare(left: &Turn, right: &Turn) -> Option<Difference> {
    let steps = left.saved.iter().zip(&right.saved);
    let differing = steps
        .enumerate()
        .find(|(_, (left, right))| left.input != right.input || left.output != right.output);
    if let Some((step, (left, right))) = differing {
        return Some(Difference {
            step,
            was: format!("{left:?}"),
            is: format!("{right:?}"),
        });
    }
    let has_more = left.saved.len() != right.saved.len();
    (has_more || left.memory != right.memory).then(|| Difference {
        step: left.saved.len().min(right.saved.len()),
        was: format!("{} steps, memory {:02x?}", left.saved.len(), left.memory),
        is: format!("{} steps, memory {:02x?}", right.saved.len(), right.memory),
    })
}
