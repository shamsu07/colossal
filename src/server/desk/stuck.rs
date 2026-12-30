//! Whatever goes on only when a person does something, in a boundary and at all depths inside.
//!
//! The core has no list of these, so this goes through all agents, a part at a time. A page says
//! where the next one goes on, and may be empty.

use colossal_core::{
    Agent, AgentRef, Attempt, Boundary, BoundaryId, Call, CallName, CallState, EffectId, Key, Part,
    Place, Right, Row, Rows, Section, ToolRequest, Wait, WaitOn, may,
};
use colossal_door::view::{self, Needs, Said, Stuck};
use colossal_door::{Code, Hash, Problem};

use colossal_gateway::{Method, Request};

use super::agents::{
    FIRST_EFFECT, bad_cursor, is_held, name_of, place_of, read_member, write_member,
};
use super::pages::{BYTES, Budget};
use super::visitor::{Result, Visitor, read};

/// Where a page ended: the last member of a boundary that is done.
#[derive(Clone, Copy)]
struct Cursor {
    boundary: BoundaryId,
    last: Option<Place>,
}

pub(crate) fn stuck(
    rows: &dyn Rows,
    visitor: &Visitor,
    root: BoundaryId,
    (cursor, limit): (Option<&str>, u32),
) -> Result<view::Page<Stuck>> {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut at = match cursor {
        Some(cursor) => read_cursor(rows, visitor, root, cursor)?,
        None => Cursor {
            boundary: root,
            last: None,
        },
    };
    let mut items = Vec::new();
    let mut budget = Budget::new();
    while items.len() < limit && !budget.is_spent() {
        budget.spend(0);
        let Some(member) = next_member(rows, at)? else {
            if at.boundary == root {
                return Ok(view::Page { items, next: None });
            }
            at = out(rows, at.boundary)?;
            continue;
        };
        at.last = Some(member);
        match member {
            Place::Agent(agent) => {
                let needs = needs(rows, agent)?;
                if needs.is_empty() {
                    continue;
                }
                let head: Agent = read(rows, &Key::Agent(agent, Part::Head))?;
                let place = place_of(rows, visitor.caller.home, agent)?.to_string();
                for needs in needs {
                    budget.spend(size(&needs));
                    items.push(Stuck {
                        place: place.clone(),
                        agent: head.name.0.clone(),
                        needs,
                    });
                }
            }
            Place::Boundary(inside) => {
                if may(rows, visitor.caller, Right::Read, inside, visitor.now)?.is_ok() {
                    at = Cursor {
                        boundary: inside,
                        last: None,
                    };
                }
            }
        }
    }
    let next = Some(write_cursor(at));
    Ok(view::Page { items, next })
}

/// After the last one, in the order of the rows.
fn next_member(rows: &dyn Rows, at: Cursor) -> Result<Option<Place>> {
    let first = at.last.unwrap_or(Place::Boundary(BoundaryId::OUTERMOST));
    let end = Section::Door(
        Place::Boundary(BoundaryId::OUTERMOST),
        Box::new(colossal_core::Door::Among),
    );
    let first = Key::Boundary(at.boundary, Section::Member(first));
    let end = Key::Boundary(at.boundary, end);
    for row in rows.scan(&first..&end).take(2) {
        if let (Key::Boundary(_, Section::Member(member)), _) = row?
            && Some(member) != at.last
        {
            return Ok(Some(member));
        }
    }
    Ok(None)
}

/// Behind this boundary, in the one around it.
fn out(rows: &dyn Rows, boundary: BoundaryId) -> Result<Cursor> {
    let head: Boundary = read(rows, &Key::Boundary(boundary, Section::Head))?;
    Ok(Cursor {
        boundary: head.parent.ok_or_else(bad_cursor)?,
        last: Some(Place::Boundary(boundary)),
    })
}

fn write_cursor(at: Cursor) -> String {
    let last = match at.last {
        None => String::new(),
        Some(Place::Boundary(id)) => format!("b{}", id.0),
        Some(Place::Agent(agent)) => format!("a{}", write_member(agent)),
    };
    format!("{}.{last}", at.boundary.0)
}

/// Whoever sends another boundary than one that they may see hears that it isn't one of ours.
fn read_cursor(rows: &dyn Rows, visitor: &Visitor, root: BoundaryId, text: &str) -> Result<Cursor> {
    let (boundary, last) = text.split_once('.').ok_or_else(bad_cursor)?;
    let id = |text: &str| text.parse().map(BoundaryId).map_err(|_| bad_cursor());
    let boundary = id(boundary)?;
    let last = match last.split_at_checked(1) {
        None => None,
        Some(("b", last)) => Some(Place::Boundary(id(last)?)),
        Some(("a", last)) => Some(Place::Agent(read_member(last)?)),
        Some(_) => return Err(bad_cursor().into()),
    };
    let mut next = Some(boundary);
    while let Some(id) = next.filter(|id| *id != root) {
        let head = rows.get(&Key::Boundary(id, Section::Head))?;
        next = match head {
            Some(Row::Boundary(head)) => head.parent,
            Some(_) | None => None,
        };
    }
    let is_inside = next == Some(root);
    if !is_inside || may(rows, visitor.caller, Right::Read, boundary, visitor.now)?.is_err() {
        return Err(bad_cursor().into());
    }
    Ok(Cursor { boundary, last })
}

/// What one agent needs of a person.
fn needs(rows: &dyn Rows, agent: AgentRef) -> Result<Vec<Needs>> {
    let head: Agent = read(rows, &Key::Agent(agent, Part::Head))?;
    let held = is_held(&head).map(|held| Needs::Resume { held });
    let mut needs = Vec::from_iter(held);
    if head.calls > 0 {
        calls(rows, agent, &mut needs)?;
    }
    if head.waits > 0 {
        questions(rows, agent, &mut needs)?;
    }
    Ok(needs)
}

/// Those that a person has to agree to, and those of which nobody knows whether they happened.
fn calls(rows: &dyn Rows, agent: AgentRef, needs: &mut Vec<Needs>) -> Result<()> {
    let first = Key::Agent(agent, Part::Call(FIRST_EFFECT));
    let end = Key::Agent(agent, Part::Request(FIRST_EFFECT));
    let mut bytes = 0;
    for row in rows.scan(&first..&end) {
        let (Key::Agent(_, Part::Call(effect)), Row::Call(call)) = row? else {
            continue;
        };
        let Some(more) = call_needs(rows, (agent, effect), &call)? else {
            continue;
        };
        bytes += size(&more);
        needs.push(more);
        if bytes > BYTES {
            break;
        }
    }
    Ok(())
}

/// None if it goes on by itself.
fn call_needs(
    rows: &dyn Rows,
    (agent, effect): (AgentRef, EffectId),
    call: &Call,
) -> Result<Option<Needs>> {
    Ok(match call.state {
        CallState::Asking => Some(decide(rows, agent, effect, call)?),
        CallState::Unknown { since } => Some(settle(rows, agent, effect, call, since)?),
        CallState::Paused { .. }
        | CallState::Ready { .. }
        | CallState::Sent { .. }
        | CallState::Claimed { .. } => None,
    })
}

fn word(method: Method) -> &'static str {
    match method {
        Method::Get => "GET",
        Method::Head => "HEAD",
        Method::Options => "OPTIONS",
        Method::Delete => "DELETE",
        Method::Post => "POST",
        Method::Put => "PUT",
        Method::Patch => "PATCH",
    }
}

/// The exact request, since a person agrees to nothing else.
fn decide(rows: &dyn Rows, agent: AgentRef, effect: EffectId, call: &Call) -> Result<Needs> {
    let request: ToolRequest = read(rows, &Key::Agent(agent, Part::Request(effect)))?;
    let wait: Wait = read(rows, &Key::Agent(agent, Part::Wait(effect)))?;
    let hash = Hash(request.digest(call.terms.worst));
    let (method, headers, body) = match Request::decode(&request.content) {
        Ok(Request {
            method,
            headers,
            body,
            ..
        }) => (Some(method), headers.into(), body),
        Err(_) => (None, Vec::new(), request.content),
    };
    Ok(Needs::Decide {
        call: name_of(agent, effect, call.attempt),
        tool: request.tool.0,
        method: method.map(|method| word(method).to_owned()),
        address: request.address,
        headers,
        body: view::text(&body),
        most: call.terms.worst.into(),
        until: wait.deadline.0,
        request: hash,
    })
}

fn settle(
    rows: &dyn Rows,
    agent: AgentRef,
    effect: EffectId,
    call: &Call,
    since: colossal_core::Time,
) -> Result<Needs> {
    let request: ToolRequest = read(rows, &Key::Agent(agent, Part::Request(effect)))?;
    Ok(Needs::Settle {
        call: name_of(agent, effect, call.attempt),
        tool: request.tool.0,
        address: request.address,
        most: call.terms.worst.into(),
        since: since.0,
    })
}

fn questions(rows: &dyn Rows, agent: AgentRef, needs: &mut Vec<Needs>) -> Result<()> {
    let first = Key::Agent(agent, Part::Wait(FIRST_EFFECT));
    let end = Key::Agent(agent, Part::Tag(colossal_core::Name::default()));
    let mut bytes = 0;
    for row in rows.scan(&first..&end) {
        if let (Key::Agent(_, Part::Wait(effect)), Row::Wait(wait)) = row?
            && wait.on == WaitOn::Person
            && bytes <= BYTES
        {
            let asked = question(rows, (agent, effect), &wait)?;
            bytes += size(&asked);
            needs.push(asked);
        }
    }
    Ok(())
}

fn question(rows: &dyn Rows, (agent, effect): (AgentRef, EffectId), wait: &Wait) -> Result<Needs> {
    let text: Vec<u8> = read(rows, &Key::Agent(agent, Part::Question(effect)))?;
    Ok(Needs::Answer {
        question: name_of(agent, effect, 0),
        text: Said::of(&text),
        until: wait.deadline.0,
    })
}

/// One question by its name.
pub(crate) fn asked(rows: &dyn Rows, visitor: &Visitor, call: CallName) -> Result<Stuck> {
    let CallName { agent, effect } = call;
    let needs = match rows.get(&Key::Agent(agent, Part::Wait(effect)))? {
        Some(Row::Wait(wait)) if wait.on == WaitOn::Person => {
            Some(question(rows, (agent, effect), &wait)?)
        }
        Some(_) | None => None,
    };
    one(rows, visitor, agent, needs)
}

/// One call by the name of its last attempt, if a person has to agree to it or settle it.
pub(crate) fn called(rows: &dyn Rows, visitor: &Visitor, attempt: Attempt) -> Result<Stuck> {
    let CallName { agent, effect } = attempt.call;
    let needs = match rows.get(&Key::Agent(agent, Part::Call(effect)))? {
        Some(Row::Call(call)) if call.attempt == attempt.number => {
            call_needs(rows, (agent, effect), &call)?
        }
        Some(_) | None => None,
    };
    one(rows, visitor, agent, needs)
}

/// Whoever may not see the agent hears the same as if it needed nothing.
fn one(rows: &dyn Rows, visitor: &Visitor, agent: AgentRef, needs: Option<Needs>) -> Result<Stuck> {
    visitor.check(Right::Read)?;
    let missing = || Problem::new(Code::NoCall, "nothing of this name waits for a person");
    let Some(Row::Agent(head)) = rows.get(&Key::Agent(agent, Part::Head))? else {
        return Err(missing().into());
    };
    let may = may(
        rows,
        visitor.caller,
        Right::Read,
        head.boundary,
        visitor.now,
    )?;
    match needs {
        Some(needs) if may.is_ok() => Ok(Stuck {
            place: place_of(rows, visitor.caller.home, agent)?.to_string(),
            agent: head.name.0.clone(),
            needs,
        }),
        Some(_) | None => Err(missing().into()),
    }
}

fn size(needs: &Needs) -> u64 {
    match needs {
        Needs::Resume { .. } => 0,
        Needs::Answer { text, .. } => text.as_json().len() as u64,
        Needs::Decide {
            address,
            headers,
            body,
            ..
        } => {
            let headers = headers.iter().map(|(name, value)| name.len() + value.len());
            (address.len() + headers.sum::<usize>() + body.len()) as u64
        }
        Needs::Settle { address, .. } => address.len() as u64,
    }
}
