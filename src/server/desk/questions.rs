//! The answers to questions, each with the right that it takes.

use colossal_core::{
    Boundary, BoundaryId, Digest, Key, Name, Part, Place, RequestId, Right, Rows, Section, reply,
};
use colossal_door::view::{self, RequestState, Said};
use colossal_door::{Answer, CallId, Code, Json, Page, Path, Problem, Question, RequestName};

use super::followers::{Follower, Subject};
use super::visitor::{Named, Result, Visitor, find_agent, read};
use super::{Reaction, agents, places, stuck, versions, why};

pub(crate) fn answer(
    rows: &dyn Rows,
    visitor: &Visitor,
    path: &Path,
    question: Question,
) -> Result<Reaction> {
    let inside = if question.has_place() {
        visitor.check(Right::Read)?;
        visitor.find_inside(rows, Right::Read, path)?
    } else {
        visitor.home()
    };
    let now = visitor.now;
    let find = |name: &Name| find_agent(rows, &inside, name);
    let own = || own_boundary(&inside);
    let json = match question {
        Question::Me => me(rows, visitor)?,
        Question::Request(name) | Question::Reply(name) => request(rows, visitor, name)?,

        Question::Agents(page) => Json::of(&agents::list(rows, &inside, split(&page), now)?),
        Question::Agent(name) | Question::Watch(name) => {
            Json::of(&agents::detail(rows, find(&name)?, &inside.path, now)?)
        }
        Question::Why(name) => Json::of(&why::why(rows, find(&name)?, &inside.path, now)?),
        Question::Turns(name) => Json::of(&agents::turns(rows, find(&name)?)?),
        Question::Values(name, page) => {
            Json::of(&agents::values(rows, find(&name)?, split(&page))?)
        }
        Question::Value { agent, value } => {
            Json::of(&agents::one_value(rows, find(&agent)?, value)?)
        }
        Question::Lists(name, page) => Json::of(&agents::lists(rows, find(&name)?, split(&page))?),
        Question::Items {
            agent,
            list,
            from,
            limit,
        } => Json::of(&agents::items(rows, find(&agent)?, &list, (from, limit))?),

        Question::Programs(page) => Json::of(&places::programs(rows, own()?, split(&page))?),
        Question::Program(name) => return versions::program(rows, visitor, &inside, name),
        Question::OfferedProgram(name) => {
            Json::of(&places::offered(rows, (own()?, &inside.path), name)?)
        }
        Question::Tools => Json::of(&places::tools(rows, own()?)?),
        Question::Tool(name) => Json::of(&places::tool(rows, (own()?, &inside.path), &name)?),
        Question::Boundaries(page) => {
            Json::of(&places::boundaries(rows, visitor, &inside, split(&page))?)
        }
        Question::Boundary => boundary(rows, visitor, &inside)?,
        Question::Doors => Json::of(&places::doors(rows, visitor.caller.home, inside.place)?),
        Question::People(page) => Json::of(&places::people(rows, own()?, split(&page))?),
        Question::Stuck(page) => Json::of(&stuck::stuck(rows, visitor, own()?, split(&page))?),
        Question::Asked(CallId(attempt)) => Json::of(&stuck::asked(rows, visitor, attempt.call)?),
        Question::Called(CallId(attempt)) => Json::of(&stuck::called(rows, visitor, attempt)?),

        Question::Cluster => {
            check_outermost(visitor)?;
            return Ok(Reaction::Cluster);
        }
        Question::Metrics => {
            check_outermost(visitor)?;
            return Ok(Reaction::Answer(Answer::Text(metrics().to_text())));
        }
    };
    Ok(Reaction::Answer(Answer::Found(json)))
}

/// The same, and how it goes on for someone who waits or watches.
pub(crate) fn follow(
    rows: &dyn Rows,
    visitor: &Visitor,
    path: &Path,
    question: Question,
) -> Result<Reaction> {
    let subject = if let Question::Reply(name) = &question {
        let state = state_of(rows, visitor.caller, name.id())?;
        (state == Some(view::RequestState::Waiting)).then_some(Subject::Reply(*name))
    } else if let Question::Watch(name) = &question {
        visitor.check(Right::Read)?;
        let inside = visitor.find_inside(rows, Right::Read, path)?;
        let agent = find_agent(rows, &inside, name)?;
        Some(Subject::Agent(agent, Digest([0; 32])))
    } else {
        None
    };
    let answer = answer(rows, visitor, path, question)?;
    Ok(match (subject, answer) {
        (Some(subject), Reaction::Answer(Answer::Found(json))) => {
            let subject = match subject {
                Subject::Agent(agent, _) => Subject::Agent(agent, Digest::of(&json.0)),
                other => other,
            };
            let signature = visitor.signature();
            Reaction::Follow(json, Follower { signature, subject })
        }
        (_, answer) => answer,
    })
}

/// What nobody measures yet isn't there.
fn metrics() -> view::Metrics {
    view::Metrics {
        // There is one so far, and it has just said that these rows are new.
        partitions_answering: Some(1.0),
        ..view::Metrics::default()
    }
}

/// The machines are the business of those who run them.
fn check_outermost(visitor: &Visitor) -> Result<()> {
    visitor.check(Right::Read)?;
    if visitor.caller.home == BoundaryId::OUTERMOST {
        return Ok(());
    }
    Err(Problem::denied(Code::NoRight).into())
}

fn me(rows: &dyn Rows, visitor: &Visitor) -> Result<Json> {
    let home: Boundary = read(rows, &Key::Boundary(visitor.caller.home, Section::Head))?;
    Ok(Json::of(&view::Me {
        name: visitor.person.name.0.clone(),
        person: visitor.caller.number.0,
        home: home.name.0,
        rights: visitor.person.rights.iter().copied().collect(),
    }))
}

fn request(rows: &dyn Rows, visitor: &Visitor, name: RequestName) -> Result<Json> {
    let state = state_of(rows, visitor.caller, name.id())?;
    let state = state.ok_or_else(|| {
        let message = "no such request of yours, or it is forgotten: an hour after its answer";
        Problem::new(Code::NoRequest, message)
    })?;
    Ok(Json::of(&view::Request::new(name, state)))
}

/// None if nobody knows of it.
pub(crate) fn state_of(
    rows: &dyn Rows,
    caller: colossal_core::Caller,
    id: RequestId,
) -> Result<Option<RequestState>> {
    let Some((_, reply)) = reply(rows, caller, id)? else {
        return Ok(None);
    };
    Ok(Some(match reply {
        colossal_core::Reply::Done => RequestState::Done,
        colossal_core::Reply::Waiting => RequestState::Waiting,
        colossal_core::Reply::Answered(text) => RequestState::Answered {
            reply: Said::of(&text),
        },
        colossal_core::Reply::Failed(reason) => RequestState::Failed(reason.into()),
        colossal_core::Reply::PutAside => RequestState::PutAside,
        colossal_core::Reply::Deleted => RequestState::Deleted,
    }))
}

fn split(page: &Page) -> (Option<&str>, u32) {
    (page.after.as_deref(), page.limit)
}

fn boundary(rows: &dyn Rows, visitor: &Visitor, inside: &Named) -> Result<Json> {
    let mut around = inside.path.clone();
    around.0.pop();
    let boundary = places::boundary(rows, visitor, own_boundary(inside)?, &around)?;
    Ok(Json::of(&boundary))
}

/// What only boundaries have. An agent has none of its own.
pub(crate) fn own_boundary(inside: &Named) -> Result<BoundaryId> {
    match inside.place {
        Place::Boundary(id) => Ok(id),
        Place::Agent(_) => {
            let message = format!("{} is an agent, and this is about boundaries", inside.path);
            Err(Problem {
                place: Some(inside.path.clone()),
                ..Problem::new(Code::NoBoundary, message)
            }
            .into())
        }
    }
}

/// Whether someone may still watch an agent, and how it stands. None once it is gone.
pub(crate) fn look_at(
    rows: &dyn Rows,
    visitor: &Visitor,
    agent: colossal_core::AgentRef,
) -> Result<Option<view::Detail>> {
    visitor.check(Right::Read)?;
    let Some(colossal_core::Row::Agent(head)) = rows.get(&Key::Agent(agent, Part::Head))? else {
        return Ok(None);
    };
    let may = colossal_core::may(
        rows,
        visitor.caller,
        Right::Read,
        head.boundary,
        visitor.now,
    )?;
    if may.is_err() {
        return Err(Problem::denied(Code::NoRight).into());
    }
    let place = agents::place_of(rows, visitor.caller.home, agent)?;
    agents::detail(rows, agent, &place, visitor.now).map(Some)
}
