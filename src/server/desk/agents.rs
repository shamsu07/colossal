//! What someone sees of agents.

use colossal_core::{
    Agent, AgentRef, Call, CallState, EffectId, Failure, Held, Key, Name, Part, Place,
    RecordNumber, Row, Rows, Section, Span, Stage, StepNumber, Time, ToolRequest, TurnNumber, Wait,
    WaitOn, is_running, value,
};
use colossal_door::view::{self, AgentState, CallStage, Detail, On, Said, TurnState};
use colossal_door::{CallId, Code, Path, Problem};
use colossal_worker::Tag;

use super::pages::{BYTES, Budget, after, page};
use super::visitor::{Named, Result, path_to, read};

/// The most waits that are shown of one agent. They are fewer if it asks much.
const WAITS: usize = 100;
/// How much of a longer text is shown where it stands among others.
const TEXT: usize = 1_000;
/// The bytes of a question that is shown whole there.
const QUESTION: usize = 4 << 10;
/// The last turns that are looked for.
const TURNS: usize = 20;

/// As it stands now, by the name of what is around it.
pub(crate) fn agent(rows: &dyn Rows, head: &Agent, place: &Path, now: Time) -> Result<view::Agent> {
    Ok(view::Agent {
        name: head.name.0.clone(),
        place: place.to_string(),
        program: head.program.name.0.clone(),
        state: state(rows, head)?,
        held: head.held,
        turn: head.turn.0,
        inbox: head.inbox.messages,
        failed_turns: head.failed,
        agents: head.budget.agents,
        bytes: head.bytes,
        spent: view::Spent::of(&head.budget, now),
        limits: head.budget.limits.into(),
    })
}

fn state(rows: &dyn Rows, head: &Agent) -> Result<AgentState> {
    Ok(match head.stage {
        Stage::Ended => AgentState::Ended,
        Stage::Idle | Stage::Open(_) if head.held.is_some() => AgentState::Held,
        Stage::Idle | Stage::Open(_) if !is_running(rows, head.boundary)? => AgentState::Stopped,
        Stage::Idle | Stage::Open(_) if head.is_ready() => AgentState::Running,
        Stage::Open(_) => AgentState::Waiting,
        Stage::Idle => AgentState::Idle,
    })
}

/// The living agents directly inside a place.
pub(crate) fn list(
    rows: &dyn Rows,
    inside: &Named,
    (cursor, limit): (Option<&str>, u32),
    now: Time,
) -> Result<view::Page<view::Agent>> {
    let view = |place: Place| -> Result<Option<view::Agent>> {
        let Place::Agent(id) = place else {
            return Ok(None);
        };
        // An agent has a row for each helper, also for those in boundaries that it made.
        let is_here = colossal_core::around(rows, place)? == Some(inside.place);
        let head: Agent = read(rows, &Key::Agent(id, Part::Head))?;
        if !is_here || head.stage == Stage::Ended {
            return Ok(None);
        }
        agent(rows, &head, &inside.path, now).map(Some)
    };
    match inside.place {
        Place::Agent(maker) => {
            let first = Part::Helper(Name(after(cursor)));
            let keys = Key::Agent(maker, first)..Key::Agent(maker, Part::Boundary(Name::default()));
            let cursor = |key: &Key| match key {
                Key::Agent(_, Part::Helper(name)) => name.0.clone(),
                _ => String::new(),
            };
            page(rows, keys, limit, cursor, |key, row| match (key, row) {
                (Key::Agent(_, Part::Helper(_)), Row::Helper(helper)) => view(Place::Agent(helper)),
                _ => Ok(None),
            })
        }
        Place::Boundary(id) => {
            let last = cursor.map(read_member).transpose()?;
            let first = last.map_or(FIRST, |last| AgentRef {
                birth: RecordNumber(last.birth.0 + 1),
                ..last
            });
            let first = Section::Member(Place::Agent(first));
            // The doors come after the members.
            let door = Section::Door(
                Place::Boundary(colossal_core::BoundaryId::OUTERMOST),
                Box::new(colossal_core::Door::Among),
            );
            let keys = Key::Boundary(id, first)..Key::Boundary(id, door);
            let cursor = |key: &Key| match key {
                Key::Boundary(_, Section::Member(Place::Agent(agent))) => write_member(*agent),
                _ => String::new(),
            };
            page(rows, keys, limit, cursor, |key, _| match key {
                Key::Boundary(_, Section::Member(member)) => view(*member),
                _ => Ok(None),
            })
        }
    }
}

const FIRST: AgentRef = AgentRef {
    id: colossal_core::AgentId(0),
    birth: RecordNumber(0),
};

pub(crate) fn write_member(agent: AgentRef) -> String {
    format!("{:x}-{}", agent.id.0, agent.birth.0)
}

pub(crate) fn read_member(text: &str) -> Result<AgentRef> {
    let agent = text.split_once('-').and_then(|(id, birth)| {
        Some(AgentRef {
            id: colossal_core::AgentId(u128::from_str_radix(id, 16).ok()?),
            birth: RecordNumber(birth.parse().ok()?),
        })
    });
    Ok(agent.ok_or_else(bad_cursor)?)
}

pub(crate) fn bad_cursor() -> Problem {
    Problem::bad_request("?after= is what a page gave as \"next\", and nothing else")
}

/// One agent with the first things that it waits for.
pub(crate) fn detail(rows: &dyn Rows, id: AgentRef, place: &Path, now: Time) -> Result<Detail> {
    let head: Agent = read(rows, &Key::Agent(id, Part::Head))?;
    let keys = Key::Agent(id, Part::Wait(FIRST_EFFECT))..Key::Agent(id, Part::Tag(Name::default()));
    let mut waits = Vec::new();
    let mut bytes = 0;
    for row in rows.scan(&keys.start..&keys.end).take(WAITS) {
        if bytes > BYTES {
            break;
        }
        if let (Key::Agent(_, Part::Wait(effect)), Row::Wait(open)) = row? {
            waits.push(wait(rows, (id, effect), &open, &mut bytes)?);
        }
    }
    let agent = agent(rows, &head, place, now)?;
    Ok(Detail { agent, waits })
}

/// Not above any other.
pub(crate) const FIRST_EFFECT: EffectId = EffectId {
    turn: TurnNumber(0),
    step: StepNumber(0),
    place: 0,
};

/// Adds the bytes that it reads to `bytes`.
fn wait(
    rows: &dyn Rows,
    (agent, effect): (AgentRef, EffectId),
    open: &Wait,
    bytes: &mut u64,
) -> Result<view::Wait> {
    let on = match open.on {
        WaitOn::Message => On::Message,
        WaitOn::Timer => On::Timer,
        WaitOn::Person => {
            let json: Vec<u8> = read(rows, &Key::Agent(agent, Part::Question(effect)))?;
            *bytes += json.len() as u64;
            let whole = Said::of(&json);
            let start = (json.len() > QUESTION).then(|| Said::text(&cut(&whole.to_text())));
            On::Answer {
                question: name_of(agent, effect, 0),
                cut: start.is_some(),
                text: start.unwrap_or(whole),
            }
        }
        WaitOn::Call => {
            let call: Call = read(rows, &Key::Agent(agent, Part::Call(effect)))?;
            let request: ToolRequest = read(rows, &Key::Agent(agent, Part::Request(effect)))?;
            *bytes += request.content.len() as u64;
            On::Call {
                call: name_of(agent, effect, call.attempt),
                tool: request.tool.0,
                address: cut(&request.address),
                stage: match call.state {
                    CallState::Asking => CallStage::Asking,
                    CallState::Paused { .. } => CallStage::Paused,
                    CallState::Ready { .. } => CallStage::Ready,
                    CallState::Sent { .. } | CallState::Claimed { .. } => CallStage::Sent,
                    CallState::Unknown { .. } => CallStage::Unknown,
                },
                attempts: call.attempt,
            }
        }
    };
    Ok(view::Wait {
        tag: written(&open.tag),
        until: open.deadline.0,
        on,
    })
}

/// The tag that the program gave, without what it waits for.
pub(crate) fn written(tag: &Name) -> String {
    match colossal_worker::Wait::of(tag)
        .as_ref()
        .map(colossal_worker::Wait::tag)
    {
        Some(Tag::Name(name)) => name.clone(),
        Some(Tag::Number(number)) => number.to_string(),
        None => tag.0.clone(),
    }
}

/// The name under which people answer a question or settle an attempt.
pub(crate) fn name_of(agent: AgentRef, effect: EffectId, number: u32) -> String {
    let call = colossal_core::CallName { agent, effect };
    CallId(colossal_core::Attempt { call, number }).to_string()
}

fn cut(text: &str) -> String {
    let mut characters = text.chars();
    let mut start: String = characters.by_ref().take(TEXT).collect();
    if characters.next().is_some() {
        start.push('…');
    }
    start
}

/// The last turns of which something is kept, the newest first.
pub(crate) fn turns(rows: &dyn Rows, agent: AgentRef) -> Result<view::Page<view::Turn>> {
    let head: Agent = read(rows, &Key::Agent(agent, Part::Head))?;
    let mut items = Vec::new();
    let mut bytes = 0;
    let numbers = (1..=head.turn.0).rev().take(TURNS);
    for number in numbers {
        if bytes > BYTES {
            break;
        }
        let turn = TurnNumber(number);
        let kept = |part| rows.get(&Key::Agent(agent, part));
        let state = match head.stage {
            Stage::Open(open) if turn == head.turn => Some(TurnState::Open {
                version: open.code.0,
                steps: open.step.0,
                ran: open.ran.0,
            }),
            Stage::Open(_) | Stage::Idle | Stage::Ended => match kept(Part::Failure(turn))? {
                Some(Row::Failure(failure)) => Some(TurnState::Failed(failure.reason.into())),
                Some(_) | None => match kept(Part::Reply(turn))? {
                    Some(Row::Bytes(reply)) => {
                        bytes += reply.len() as u64;
                        let reply = Said::of(&reply);
                        Some(TurnState::Done { reply })
                    }
                    Some(_) | None => None,
                },
            },
        };
        items.extend(state.map(|state| view::Turn {
            turn: number,
            state,
        }));
    }
    Ok(view::Page { items, next: None })
}

/// The last turn that failed, if it isn't long ago.
pub(crate) fn last_failed(
    rows: &dyn Rows,
    agent: AgentRef,
    last: TurnNumber,
) -> Result<Option<view::Turn>> {
    for number in (1..=last.0).rev().take(TURNS) {
        let key = Key::Agent(agent, Part::Failure(TurnNumber(number)));
        if let Some(Row::Failure(Failure { reason, .. })) = rows.get(&key)? {
            let state = TurnState::Failed(reason.into());
            return Ok(Some(view::Turn {
                turn: number,
                state,
            }));
        }
    }
    Ok(None)
}

pub(crate) fn values(
    rows: &dyn Rows,
    agent: AgentRef,
    (cursor, limit): (Option<&str>, u32),
) -> Result<view::Values> {
    let first = Part::Value(Name(after(cursor)));
    let keys = Key::Agent(agent, first)..Key::Agent(agent, Part::List(Name::default()));
    page(rows, keys, limit, name_in, |key, row| match row {
        Row::Bytes(value) => Ok(Some(view::AgentValue {
            name: name_in(key),
            bytes: value.len() as u64,
        })),
        _ => Ok(None),
    })
}

pub(crate) fn lists(
    rows: &dyn Rows,
    agent: AgentRef,
    (cursor, limit): (Option<&str>, u32),
) -> Result<view::Lists> {
    let first = Part::List(Name(after(cursor)));
    let keys = Key::Agent(agent, first)..Key::Agent(agent, Part::Item(Name::default(), 0));
    page(rows, keys, limit, name_in, |key, row| match row {
        Row::Span(span) if !span.is_empty() => Ok(Some(view::List {
            name: name_in(key),
            length: span.len(),
        })),
        _ => Ok(None),
    })
}

fn name_in(key: &Key) -> String {
    match key {
        Key::Agent(_, Part::Value(name) | Part::List(name)) => name.0.clone(),
        _ => String::new(),
    }
}

/// Neither shows what an open turn wrote, since that may still come to nothing.
const SAVED: StepNumber = StepNumber(0);

pub(crate) fn one_value(rows: &dyn Rows, agent: AgentRef, name: Name) -> Result<view::Value> {
    let value = value(rows, agent, &name, SAVED)?;
    let value = value
        .ok_or_else(|| Problem::new(Code::NoValue, format!("the agent has no value {}", name.0)))?;
    Ok(view::Value {
        name: name.0,
        value: Said::of(&value),
    })
}

pub(crate) fn items(
    rows: &dyn Rows,
    agent: AgentRef,
    list: &Name,
    (from, limit): (u64, u32),
) -> Result<view::Items> {
    let key = Key::Agent(agent, Part::List(list.clone()));
    let span = match rows.get(&key)? {
        Some(Row::Span(span)) => span,
        Some(_) | None => Span::default(),
    };
    if span.is_empty() {
        let message = format!("the agent has no list {}", list.0);
        return Err(Problem::new(Code::NoValue, message).into());
    }
    let mut items = Vec::new();
    let mut budget = Budget::new();
    for place in from..from.saturating_add(limit.into()).min(span.len()) {
        if budget.is_spent() {
            break;
        }
        for item in colossal_core::items(rows, agent, list, place..place + 1, SAVED)? {
            budget.spend(item.len() as u64);
            items.push(Said::of(&item));
        }
    }
    let length = span.len();
    Ok(view::Items {
        from,
        items,
        length,
    })
}

/// Whether a person has to do something before it goes on.
pub(crate) fn is_held(head: &Agent) -> Option<Held> {
    head.held.filter(|_| head.stage != Stage::Ended)
}

/// By what the visitor calls the place around it.
pub(crate) fn place_of(
    rows: &dyn Rows,
    home: colossal_core::BoundaryId,
    agent: AgentRef,
) -> Result<Path> {
    let around = colossal_core::around(rows, Place::Agent(agent))?;
    let around = around.unwrap_or(Place::Boundary(home));
    Ok(path_to(rows, home, around)?.unwrap_or_default())
}
