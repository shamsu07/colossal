//! What followers hear when their request or agent is looked at.

use colossal_core::{
    Agent, AgentRef, CallName, Digest, Key, Part, Right, Row, Rows, Time, ToolRequest, may,
};
use colossal_door::view::{AgentState, Request, RequestState};
use colossal_door::{Answer, Code, Json, Problem, Speech};

use super::followers::{AskId, Audience, Follower, Subject};
use super::questions::{look_at, state_of};
use super::visitor::{Result, Visitor, read};

pub(crate) enum Look {
    Same,
    /// The agent changed.
    Agent(Json, Digest),
    Last(Answer),
}

pub(crate) fn look(rows: &dyn Rows, follower: &Follower, now: Time) -> Look {
    let look = Visitor::meet(rows, follower.signature, now)
        .and_then(|visitor| look_with(rows, &visitor, &follower.subject));
    look.unwrap_or_else(|stop| Look::Last(Problem::from(stop).into()))
}

fn look_with(rows: &dyn Rows, visitor: &Visitor, subject: &Subject) -> Result<Look> {
    match subject {
        Subject::Reply(name) | Subject::Live(name, _) => {
            Ok(match state_of(rows, visitor.caller, name.id())? {
                Some(RequestState::Waiting) => Look::Same,
                Some(state) => Look::Last(Answer::Found(Json::of(&Request::new(*name, state)))),
                None => Look::Last(Problem::ask_again().into()),
            })
        }
        Subject::Agent(agent, last) => {
            let Some(detail) = look_at(rows, visitor, *agent)? else {
                let problem = Problem::new(Code::NoAgent, "the agent has ended");
                return Ok(Look::Last(problem.into()));
            };
            let json = Json::of(&detail);
            let digest = Digest::of(&json.0);
            Ok(if detail.agent.state == AgentState::Ended {
                Look::Last(Answer::Found(json))
            } else if digest == *last {
                Look::Same
            } else {
                Look::Agent(json, digest)
            })
        }
    }
}

/// Who of an agent's followers hears a call: those who watch the agent, and those whose message its
/// turn took in, as long as they may read what is there.
pub(crate) fn audience(
    rows: &dyn Rows,
    call: CallName,
    followers: &[(AskId, Follower)],
    now: Time,
) -> Result<Audience> {
    let request: ToolRequest = read(rows, &Key::Agent(call.agent, Part::Request(call.effect)))?;
    let head: Agent = read(rows, &Key::Agent(call.agent, Part::Head))?;
    let mut hearers = Vec::new();
    for (id, follower) in followers {
        let caller = follower.signature.caller;
        let is_theirs = match &follower.subject {
            Subject::Reply(_) => false,
            Subject::Agent(..) => true,
            Subject::Live(name, _) => {
                let taken = Key::Agent(call.agent, Part::Taken(caller, name.id()));
                head.turn == call.effect.turn && rows.get(&taken)?.is_some()
            }
        };
        if is_theirs && may(rows, caller, Right::Read, head.boundary, now)?.is_ok() {
            hearers.push(*id);
        }
    }
    Ok(Audience {
        tool: request.tool,
        speech: speech(&request.address),
        hearers,
    })
}

/// How a provider answers at this address. Gateways read prices by the same ends.
fn speech(address: &str) -> Speech {
    let path = address.split(['?', '#']).next().unwrap_or(address);
    if path.ends_with("/messages") {
        Speech::Messages
    } else if path.ends_with("/chat/completions") {
        Speech::ChatCompletions
    } else if path.ends_with("/responses") {
        Speech::Responses
    } else {
        Speech::Other
    }
}

/// The agent that people gave this name, for someone who wants to hear it. None if it is gone, or if
/// they may not read what is there.
pub(crate) fn heard_agent(
    rows: &dyn Rows,
    visitor: &Visitor,
    boundary: colossal_core::BoundaryId,
    name: &colossal_core::Name,
) -> Result<Option<AgentRef>> {
    if may(rows, visitor.caller, Right::Read, boundary, visitor.now)?.is_err() {
        return Err(Problem::denied(Code::NoRight).into());
    }
    Ok(colossal_core::find_agent(rows, boundary, name)?)
}

/// Whether a person has this key.
pub(crate) fn has_key(
    rows: &dyn Rows,
    person: colossal_core::Caller,
    key: colossal_core::Digest,
) -> Result<bool> {
    let section = colossal_core::Section::Person(person.number);
    let person = rows.get(&Key::Boundary(person.home, section))?;
    Ok(matches!(person, Some(Row::Person(person)) if person.key == key))
}
