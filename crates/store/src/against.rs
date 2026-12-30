//! What a step's record is packed against: rows of its open turn, which the leader and every machine
//! that applies the record find the same.
//!
//! The core promises that these rows stay until the step is applied or its turn has ended
//! (`colossal_core`, rule 16). If the turn has ended, the core refuses the step whatever it asked
//! for, so nobody needs the rows. A machine that finds others has another state than the leader had,
//! and stops: the record's [`Original`](crate::squeeze::Original) doesn't fit them.

use colossal_core::{
    Agent, Body, EffectId, Event, Key, Message, Outcome, Part, Queued, Row, Rows, SavedStep, Stage,
    Step, StepNumber, ToolRequest, TurnNumber,
};
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// The rows may be so many times as long as what is packed, and this much on top. Else a turn that
/// made one long request could have every machine read it again for each of its small steps.
const TIMES: usize = 4;
const ON_TOP: usize = 64 << 10;
/// The most steps of which the answers are read.
const STEPS: u32 = 100;

const MISSING: Error = Error::Damaged("state, which lacks what a step was packed against");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Against {
    /// The turn's longest request.
    request: Option<EffectId>,
    /// The texts that this step and those after it were given, the packed one included.
    since: StepNumber,
}

/// The step's agent, if the step comes next. Else the core refuses the step.
pub(crate) fn next_of(rows: &dyn Rows, step: &Step) -> Result<Option<Agent>> {
    let head: Option<Agent> = get(rows, step, Part::Head)?;
    Ok(
        head.filter(|head| {
            head.stage != Stage::Ended && head.next_step() == (step.turn, step.step)
        }),
    )
}

impl Against {
    /// Picks rows for what this step asks for, which has so many bytes, and reads them. `None` if it
    /// isn't a step of an open turn, or there are none that are worth it.
    pub(crate) fn choose(
        rows: &dyn Rows,
        step: &Step,
        length: usize,
    ) -> Result<Option<(Self, Vec<u8>)>> {
        let Some(Agent {
            stage: Stage::Open(turn),
            ..
        }) = next_of(rows, step)?
        else {
            return Ok(None);
        };
        let mut room = length * TIMES + ON_TOP;
        let request = turn.longest.and_then(|longest| {
            room = room.checked_sub(usize::try_from(longest.bytes).ok()?)?;
            Some(longest.call)
        });
        // What came before the longest request is in it.
        let first = turn.longest.map_or(1, |longest| longest.call.step.0 + 1);
        let first = first.max(step.step.0.saturating_sub(STEPS));
        let mut since = step.step.0 + 1;
        // The newest first.
        let mut found = Vec::new();
        while since > first {
            let texts = texts(rows, step, StepNumber(since - 1))?;
            let Some(left) = room.checked_sub(texts.len()) else {
                break;
            };
            room = left;
            since -= 1;
            found.push(texts);
        }
        let against = Self {
            request,
            since: StepNumber(since),
        };
        let mut base = against.request(rows, step)?;
        base.extend(found.into_iter().rev().flatten());
        Ok((!base.is_empty()).then_some((against, base)))
    }

    /// The rows' texts, for the step that comes next.
    pub(crate) fn read(self, rows: &dyn Rows, step: &Step) -> Result<Vec<u8>> {
        let mut base = self.request(rows, step)?;
        for number in self.since.0..=step.step.0 {
            base.extend(texts(rows, step, StepNumber(number))?);
        }
        Ok(base)
    }

    fn request(self, rows: &dyn Rows, step: &Step) -> Result<Vec<u8>> {
        let Some(effect) = self.request else {
            return Ok(Vec::new());
        };
        let request: Option<ToolRequest> = get(rows, step, Part::Request(effect))?;
        Ok(request.ok_or(MISSING)?.content)
    }
}

/// The texts that a step of the turn was given: `step` itself, or one before it.
fn texts(rows: &dyn Rows, step: &Step, number: StepNumber) -> Result<Vec<u8>> {
    let mut texts = Vec::new();
    if number != step.step {
        let saved: Option<SavedStep> = get(rows, step, Part::Step(step.turn, number))?;
        for event in &saved.ok_or(MISSING)?.events {
            texts.extend(text(event));
        }
        return Ok(texts);
    }
    let first = Key::Agent(step.agent, Part::Event(step.turn, 0));
    let end = Key::Agent(step.agent, Part::Event(TurnNumber(step.turn.0 + 1), 0));
    let events = usize::try_from(step.events).unwrap_or(usize::MAX);
    for row in rows.scan(&first..&end).take(events) {
        let queued = Queued::try_from(row?.1)?;
        texts.extend(text(&queued.event));
    }
    Ok(texts)
}

fn text(event: &Event) -> &[u8] {
    match event {
        Event::Message(Message { body, .. })
        | Event::Resolved {
            outcome: Outcome::Received(Message { body, .. }),
            ..
        } => match body {
            Body::Text(text) => text,
            Body::HelperFailed(_) => &[],
        },
        Event::Resolved {
            outcome: Outcome::Answered(answer),
            ..
        } => answer,
        Event::Resolved {
            outcome:
                Outcome::TooLarge
                | Outcome::Failed
                | Outcome::NoMoney(_)
                | Outcome::Refused(_)
                | Outcome::TimedOut
                | Outcome::Unknown
                | Outcome::Fired,
            ..
        }
        | Event::Returned { .. } => &[],
    }
}

fn get<T>(rows: &dyn Rows, step: &Step, part: Part) -> Result<Option<T>>
where
    T: TryFrom<Row, Error = std::io::Error>,
{
    let row = rows.get(&Key::Agent(step.agent, part))?;
    Ok(row.map(T::try_from).transpose()?)
}
