//! Reading the state: the head of an agent, its next events, and its values and lists as each step
//! of the open turn sees them.
//!
//! A step sees the state as it was when its turn began, and the writes of the steps before it. Those
//! are kept by step, so what an earlier step saw can still be read.

use std::collections::BTreeMap;
use std::io;
use std::iter;
use std::ops::Range;

use crate::agent::{Agent, Left, Span, Stage};
use crate::boundary::Boundary;
use crate::error::{Refusal, Result};
use crate::event::{Queued, Sender, length};
use crate::ids::{AgentRef, BoundaryId, Caller, Micros, Money, Name, StepNumber, Time, TurnNumber};
use crate::key::{Key, Part, Section};
use crate::limits;
use crate::rows::{Rows, merge, read, read_known, walk_agent};

/// An agent that others say is there. It may have ended.
pub(crate) fn agent(rows: &dyn Rows, agent: AgentRef) -> io::Result<Agent> {
    read_known(rows, &Key::Agent(agent, Part::Head))
}

pub(crate) fn find_living(rows: &dyn Rows, agent: AgentRef) -> io::Result<Option<Agent>> {
    let head: Option<Agent> = read(rows, &Key::Agent(agent, Part::Head))?;
    Ok(head.filter(|head| head.stage != Stage::Ended))
}

pub(crate) fn living(rows: &dyn Rows, agent: AgentRef) -> Result<Agent> {
    Ok(find_living(rows, agent)?.ok_or(Refusal::NoAgent)?)
}

/// `boundary` and every one around it.
pub(crate) fn levels(
    rows: &dyn Rows,
    boundary: BoundaryId,
) -> io::Result<Vec<(BoundaryId, Boundary)>> {
    let mut levels = Vec::new();
    let mut next = Some(boundary);
    while let Some(id) = next {
        let boundary: Boundary = read_known(rows, &Key::Boundary(id, Section::Head))?;
        next = boundary.parent;
        levels.push((id, boundary));
    }
    Ok(levels)
}

/// What `head` has left of its limits.
pub(crate) fn left(rows: &dyn Rows, head: &Agent, now: Time) -> io::Result<Left> {
    let (ran, saved, written) = match head.stage {
        Stage::Open(turn) => (turn.ran.0, turn.saved, turn.written),
        Stage::Idle | Stage::Ended => (0, 0, 0),
    };
    let mut left = Left {
        money: Money::MAX,
        bytes: limits::STATE.saturating_sub(head.bytes),
        time: Micros(limits::TURN.0.saturating_sub(ran)),
        steps: limits::STEPS_IN_TURN.saturating_sub(saved),
        writes: limits::WRITES_IN_TURN.saturating_sub(written),
    };
    for (_, boundary) in levels(rows, head.boundary)? {
        left.money = left.money.min(boundary.least_money(now).1);
        left.bytes = left
            .bytes
            .min(boundary.limits.bytes.saturating_sub(boundary.bytes));
    }
    Ok(left)
}

/// The events for an agent's next turn while it has none open, in the order in which they came. A
/// step that ran on the first ones finds them again, whatever came since.
pub(crate) fn inbox(
    rows: &dyn Rows,
    agent: AgentRef,
) -> impl Iterator<Item = io::Result<(Part, Queued)>> {
    let left = Part::Event(TurnNumber(0), 0);
    let end = Part::Share(Sender::Outside(Caller(0)));
    let queues = [
        Part::Inbox(0)..Part::Late(0),
        Part::Late(0)..left.clone(),
        left..end,
    ];
    let mut queues = queues.map(|parts| walk_agent(rows, agent.rows(parts), Some).peekable());
    iter::from_fn(move || {
        let queues = queues.iter_mut().filter_map(|queue| {
            let number = match queue.peek()? {
                Ok((Part::Inbox(number) | Part::Late(number) | Part::Event(_, number), _)) => {
                    *number
                }
                Ok(_) | Err(_) => 0,
            };
            Some((number, queue))
        });
        queues.min_by_key(|(number, _)| *number)?.1.next()
    })
}

/// The events that the next step can have. It may have had fewer, if some came after it began.
pub(crate) fn next_events(
    rows: &dyn Rows,
    agent: AgentRef,
    head: &Agent,
) -> io::Result<Vec<(Part, Queued)>> {
    match head.stage {
        Stage::Open(_) => {
            let events = Part::Event(head.turn, 0)..Part::Event(head.turn.next(), 0);
            let queue = walk_agent(rows, agent.rows(events), Some);
            fit(queue.take(limits::EVENTS_IN_STEP))
        }
        Stage::Idle | Stage::Ended if head.alone > 0 => fit(inbox(rows, agent).take(1)),
        Stage::Idle | Stage::Ended => fit(inbox(rows, agent).take(limits::EVENTS_IN_STEP)),
    }
}

/// So many of the first events as fit into one step.
fn fit(queue: impl Iterator<Item = io::Result<(Part, Queued)>>) -> io::Result<Vec<(Part, Queued)>> {
    let mut events = Vec::new();
    let mut bytes = 0;
    for event in queue {
        let (part, queued) = event?;
        bytes += queued.event.bytes();
        if bytes > limits::EVENT_BYTES_IN_STEP && !events.is_empty() {
            break;
        }
        events.push((part, queued));
    }
    Ok(events)
}

/// The value `name` as `step` of the turn sees it.
pub fn value(
    rows: &dyn Rows,
    agent: AgentRef,
    name: &Name,
    step: StepNumber,
) -> io::Result<Option<Vec<u8>>> {
    let first = Part::ValueDraft(name.clone(), StepNumber(0));
    let end = Part::ValueDraft(name.clone(), step);
    let drafts = walk_agent(rows, agent.rows(first..end), |_| Some(()));
    match drafts.last().transpose()? {
        Some(((), draft)) => Ok(draft),
        None => read(rows, &Key::Agent(agent, Part::Value(name.clone()))),
    }
}

/// The numbers of the items in `list` as `step` of the turn sees it.
pub(crate) fn span(
    rows: &dyn Rows,
    agent: AgentRef,
    list: &Name,
    step: StepNumber,
) -> io::Result<Span> {
    let first = Part::ListDraft(list.clone(), StepNumber(0));
    let end = Part::ListDraft(list.clone(), step);
    let drafts = walk_agent(rows, agent.rows(first..end), |_| Some(()));
    if let Some(((), span)) = drafts.last().transpose()? {
        return Ok(span);
    }
    let span = read(rows, &Key::Agent(agent, Part::List(list.clone())))?;
    Ok(span.unwrap_or_default())
}

/// The items of `list` at these places, counted from 0, as `step` of the turn sees it. Places past
/// its end are left out.
pub fn items(
    rows: &dyn Rows,
    agent: AgentRef,
    list: &Name,
    places: Range<u64>,
    step: StepNumber,
) -> io::Result<Vec<Vec<u8>>> {
    let span = span(rows, agent, list, step)?;
    let end = span.end.min(span.start.saturating_add(places.end));
    let start = end.min(span.start.saturating_add(places.start));
    let items = Part::Item(list.clone(), start)..Part::Item(list.clone(), end);
    walk_agent(rows, agent.rows(items), |_| Some(()))
        .map(|item| item.map(|((), item)| item))
        .collect()
}

/// The start of an agent's values or lists, by name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Listing<T> {
    pub first: Vec<(Name, T)>,
    /// Whether these are all. If not, names after the last one here have to be read.
    pub complete: bool,
}

/// The values that come along with `step`.
pub(crate) fn values(
    rows: &dyn Rows,
    agent: AgentRef,
    step: StepNumber,
) -> io::Result<Listing<Vec<u8>>> {
    let parts = Part::Value(Name::default())..Part::List(Name::default());
    let saved = walk_agent(rows, agent.rows(parts), |part| {
        if let Part::Value(name) = part {
            Some(name)
        } else {
            None
        }
    });
    let drafts = value_drafts(rows, agent, step)?;
    let mut bytes = 0;
    listing(merge(saved, drafts.into_iter()), |name, value: &Vec<u8>| {
        bytes += length(name.0.as_bytes()) + length(value);
        bytes <= limits::VALUES_IN_STEP
    })
}

/// The lengths of the lists that come along with `step`. An empty list is no list.
pub(crate) fn lists(
    rows: &dyn Rows,
    agent: AgentRef,
    step: StepNumber,
) -> io::Result<Listing<u64>> {
    let parts = Part::List(Name::default())..Part::Item(Name::default(), 0);
    let saved = walk_agent(rows, agent.rows(parts), |part| {
        if let Part::List(name) = part {
            Some(name)
        } else {
            None
        }
    });
    let drafts = list_drafts(rows, agent, step)?.into_iter();
    let drafts = drafts.map(|(name, span)| (name, Some(span)));
    let lengths = merge(saved, drafts).filter_map(|list| match list {
        Ok((_, span)) if span.is_empty() => None,
        Ok((name, span)) => Some(Ok((name, span.len()))),
        Err(error) => Some(Err(error)),
    });
    let mut lists = 0;
    listing(lengths, |_, _| {
        lists += 1;
        lists <= limits::LISTS_IN_STEP
    })
}

/// What the open turn made of its values before `step`. None is a deletion.
pub(crate) fn value_drafts(
    rows: &dyn Rows,
    agent: AgentRef,
    step: StepNumber,
) -> io::Result<BTreeMap<Name, Option<Vec<u8>>>> {
    let first = Part::ValueDraft(Name::default(), StepNumber(0));
    let end = Part::ListDraft(Name::default(), StepNumber(0));
    let drafts = walk_agent(rows, agent.rows(first..end), |part| {
        if let Part::ValueDraft(name, by) = part {
            Some((name, by))
        } else {
            None
        }
    });
    newest_before(step, drafts)
}

/// What the open turn made of its lists before `step`.
pub(crate) fn list_drafts(
    rows: &dyn Rows,
    agent: AgentRef,
    step: StepNumber,
) -> io::Result<BTreeMap<Name, Span>> {
    let first = Part::ListDraft(Name::default(), StepNumber(0));
    let drafts = walk_agent(rows, agent.rows_from(first), |part| {
        if let Part::ListDraft(name, by) = part {
            Some((name, by))
        } else {
            None
        }
    });
    newest_before(step, drafts)
}

fn newest_before<T>(
    step: StepNumber,
    drafts: impl Iterator<Item = io::Result<((Name, StepNumber), T)>>,
) -> io::Result<BTreeMap<Name, T>> {
    let mut newest = BTreeMap::new();
    for draft in drafts {
        let ((name, by), draft) = draft?;
        if by < step {
            newest.insert(name, draft);
        }
    }
    Ok(newest)
}

/// Takes from `all` until one doesn't fit.
fn listing<T>(
    all: impl Iterator<Item = io::Result<(Name, T)>>,
    mut fits: impl FnMut(&Name, &T) -> bool,
) -> io::Result<Listing<T>> {
    let mut first = Vec::new();
    for item in all {
        let (name, item) = item?;
        if !fits(&name, &item) {
            return Ok(Listing {
                first,
                complete: false,
            });
        }
        first.push((name, item));
    }
    Ok(Listing {
        first,
        complete: true,
    })
}
