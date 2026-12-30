//! What someone wants changed, as a command of the core. The names in it are looked up before the
//! command goes into the log, and the core checks again whether its giver may do it.

use colossal_core::{
    AgentChange, BoundaryChange, BoundaryId, Build, Caller, Command, Decision, Digest, Evidence,
    Name, NewAgent, Person, Place, Refusal, Request, Right, Rows, Tool, check_right,
};
use colossal_door::{
    About, CallChange, CallId, Change, Code, Door, Finding, Follow, How, NewKey, Part, Path,
    PersonChange, Problem, ProgramChange, RequestName, ToolChange, ToolSecret,
};
use colossal_gateway::{Answer, Key, Response};
use colossal_node::Submission;
use colossal_steps::{PRICE_LIST, has_known_prices};

use super::super::handle::Handle;
use super::Accepted;
use super::questions::own_boundary;
use super::visitor::{Named, Result, Visitor, find_agent, refuse, refused, step};

/// What someone asks for.
#[derive(Clone)]
pub(crate) struct Wanted {
    pub(crate) place: Path,
    pub(crate) id: RequestName,
    pub(crate) change: Change,
    /// From [`digest`].
    pub(crate) digest: Digest,
    pub(crate) how: How,
}

impl Wanted {
    /// Whether it can be planned with rows that may be old. The core looks for the agent by its name,
    /// and checks again whether the sender may write there. All else is planned with current ones.
    pub(crate) fn is_checked_again(&self) -> bool {
        matches!(self.change, Change::Message { .. }) && self.how != How::Try
    }
}

/// What there is to say once it is accepted.
#[derive(Clone, Debug)]
pub(crate) enum Then {
    Accepted,
    /// The agent that this message is for.
    Message(BoundaryId, Name),
    /// Whether the person has this key. Else the request was made before, with another key.
    Person(BoundaryId, Digest),
}

/// The change with everything that is known before it is made, and what to say once it is.
pub(crate) fn plan(
    rows: &dyn Rows,
    visitor: &Visitor,
    handle: &Handle,
    wanted: Wanted,
) -> Result<(Box<Submission>, Accepted)> {
    let Wanted {
        place: path,
        id,
        change,
        digest,
        how,
    } = wanted;
    if how == How::Follow(Follow::Live) {
        visitor.check(Right::Read)?;
    }
    let right = right(&change);
    visitor.check(right)?;
    let at = if change.has_place() {
        visitor.find(rows, right, &path)?
    } else {
        visitor.home()
    };
    let about = About {
        name: subject(&change),
        place: path,
    };
    let then = match &change {
        Change::Message { agent, .. } | Change::MakeAgent { agent, .. } => {
            Then::Message(own_boundary(&at)?, agent.clone())
        }
        Change::Person(PersonChange::Add {
            key: NewKey::Drawn(key) | NewKey::Theirs(key),
            ..
        }) => Then::Person(own_boundary(&at)?, *key),
        Change::Person(PersonChange::Remove(_))
        | Change::Agent(..)
        | Change::Program(..)
        | Change::Tool(..)
        | Change::MakeBoundary(..)
        | Change::Boundary(_)
        | Change::Door(..)
        | Change::Look
        | Change::Call(..) => Then::Accepted,
    };
    let command = command(rows, visitor, handle, &at, change)?;
    check(rows, visitor, &command, (right, &about))?;
    let request = Request {
        caller: visitor.caller,
        id: id.id(),
        digest,
    };
    let submission = Submission { request, command };
    let accepted = Accepted {
        signature: visitor.signature(),
        id,
        about,
        then,
        how,
        again: None,
    };
    Ok((Box::new(submission), accepted))
}

/// Whether they may do this, or what they hear if not.
fn check(
    rows: &dyn Rows,
    visitor: &Visitor,
    command: &Command,
    (right, about): (Right, &About),
) -> Result<()> {
    match check_right(rows, visitor.caller, command, visitor.now) {
        Ok(()) => Ok(()),
        Err(colossal_core::Error::Refused(refusal)) => {
            let names_call = matches!(
                command,
                Command::Answer { .. } | Command::Decide(_) | Command::Settle { .. }
            );
            let refusal = match refusal {
                // They named a call and no agent, whether that is missing or hidden.
                Refusal::NoAgent if names_call => Refusal::NoAttempt,
                // It is for those around their own boundary to decide.
                Refusal::NoBoundary if about.place.is_home() => Refusal::NoRight(right),
                other => other,
            };
            Err(refuse(rows, visitor.caller, refusal, about))
        }
        Err(colossal_core::Error::Rows(error)) => Err(error.into()),
    }
}

/// Of all that was asked for, but not of a key that the door draws anew each time. It stands in the
/// log, and takes a while for a long program.
pub(crate) fn digest(handle: &Handle, path: &Path, change: &Change) -> Digest {
    let bytes = match change {
        Change::Person(PersonChange::Add {
            name,
            rights,
            key: NewKey::Drawn(_),
        }) => postcard::to_allocvec(&(path, "person", name, rights)),
        change => postcard::to_allocvec(&(path, change)),
    };
    handle.digest(&bytes.expect("our own types can be written"))
}

/// The same as the core asks for, to refuse those without it before they learn which names there are.
fn right(change: &Change) -> Right {
    match change {
        Change::Message { .. }
        | Change::MakeAgent { .. }
        | Change::Call(_, CallChange::Answer(_)) => Right::Write,
        Change::Agent(_, change) => match change {
            AgentChange::Limit(_) => Right::Rule,
            AgentChange::Program(_) | AgentChange::End => Right::Build,
            AgentChange::Hold | AgentChange::Resume | AgentChange::EndTurn(_) => Right::Operate,
        },
        Change::Program(..) | Change::MakeBoundary(..) => Right::Build,
        Change::Tool(..) | Change::Door(..) | Change::Person(_) => Right::Rule,
        Change::Boundary(change) => match change {
            BoundaryChange::Pause | BoundaryChange::Resume => Right::Operate,
            BoundaryChange::Delete => Right::Build,
            BoundaryChange::Limit(_)
            | BoundaryChange::Entrust(_)
            | BoundaryChange::Hand(_)
            | BoundaryChange::TakeBack(_)
            | BoundaryChange::OwnTools(_)
            | BoundaryChange::Accept { .. }
            | BoundaryChange::Lock { .. }
            | BoundaryChange::Show
            | BoundaryChange::Hide
            | BoundaryChange::PutToolKey { .. }
            | BoundaryChange::RemoveToolKey(_) => Right::Rule,
        },
        Change::Look => Right::Read,
        Change::Call(_, CallChange::Decide(..) | CallChange::Settle(_)) => Right::Operate,
    }
}

/// What a sentence about it names.
fn subject(change: &Change) -> Name {
    match change {
        Change::Message { agent: name, .. }
        | Change::MakeAgent { agent: name, .. }
        | Change::Agent(name, _)
        | Change::Program(name, _)
        | Change::Tool(name, _)
        | Change::MakeBoundary(name, _)
        | Change::Boundary(
            BoundaryChange::Hand(name)
            | BoundaryChange::TakeBack(name)
            | BoundaryChange::Accept { tool: name, .. },
        )
        | Change::Person(PersonChange::Add { name, .. }) => name.clone(),
        Change::Person(PersonChange::Remove(number)) => Name(number.0.to_string()),
        Change::Boundary(_) | Change::Door(..) | Change::Look | Change::Call(..) => Name::default(),
    }
}

/// Nothing after this has the key itself.
fn put_tool_key(
    handle: &Handle,
    id: BoundaryId,
    name: Name,
    ToolSecret(key): ToolSecret,
) -> Result<Command> {
    let bad = |error| Problem::new(Code::BadToolKey, format!("{error}"));
    let key = Key::try_from(key).map_err(bad)?;
    let sealed = handle.seal(id, &name, key)?;
    let change = BoundaryChange::PutToolKey { name, sealed };
    Ok(Command::Boundary { id, change })
}

fn command(
    rows: &dyn Rows,
    visitor: &Visitor,
    handle: &Handle,
    at: &Named,
    change: Change,
) -> Result<Command> {
    let boundary = || own_boundary(at);
    Ok(match change {
        Change::Message {
            agent: name,
            text,
            otherwise_make,
        } => Command::Message {
            boundary: boundary()?,
            name,
            text: text.into_bytes(),
            otherwise_make,
        },
        Change::MakeAgent {
            agent: name,
            text,
            setup,
        } => {
            let text = text.into_bytes();
            Command::MakeAgent {
                boundary: boundary()?,
                new: NewAgent { name, setup, text },
            }
        }
        Change::Agent(name, change) => Command::Agent {
            agent: find_agent(rows, at, &name)?,
            change,
        },
        Change::Program(name, change) => program(boundary()?, name, change),
        Change::Tool(name, change) => tool(handle, boundary()?, name, change)?,
        Change::MakeBoundary(name, limits) => Command::MakeBoundary {
            parent: boundary()?,
            name,
            limits,
        },
        Change::Boundary(change) => change_of(boundary()?, change)?,
        Change::Door(door, lock) => {
            let door = find_door(rows, visitor, at, door)?;
            let change = BoundaryChange::Lock { door, lock };
            let id = boundary()?;
            Command::Boundary { id, change }
        }
        Change::Look => Command::Look {
            boundary: boundary()?,
        },
        Change::Person(change) => person(boundary()?, change),
        Change::Call(call, change) => call_command(call, change),
    })
}

fn call_command(CallId(attempt): CallId, change: CallChange) -> Command {
    match change {
        CallChange::Answer(text) => Command::Answer {
            question: attempt.call,
            text: text.into_bytes(),
        },
        CallChange::Decide(digest, verdict) => Command::Decide(Decision {
            call: attempt.call,
            digest,
            verdict,
        }),
        CallChange::Settle(finding) => Command::Settle {
            attempt,
            evidence: evidence(finding),
        },
    }
}

fn change_of(id: BoundaryId, change: BoundaryChange) -> Result<Command> {
    // Only a door that isn't ours any more says these, whose places and keys nobody has looked at.
    if let BoundaryChange::Lock { .. } | BoundaryChange::PutToolKey { .. } = change {
        return Err(Problem::bad_request("it isn't asked for like this").into());
    }
    Ok(Command::Boundary { id, change })
}

fn program(boundary: BoundaryId, name: Name, change: ProgramChange) -> Command {
    match change {
        ProgramChange::Put(text) => Command::PutProgram {
            boundary,
            name,
            // It is made of the text once that is known to be allowed.
            build: Build {
                engine: Digest([0; 32]),
                start: Digest([0; 32]),
            },
            text,
        },
        ProgramChange::Use(code) => Command::UseVersion {
            boundary,
            name,
            code,
        },
        ProgramChange::Take(code) => Command::TakeProgram {
            boundary,
            name,
            code,
        },
        ProgramChange::Remove => Command::RemoveProgram { boundary, name },
    }
}

fn tool(handle: &Handle, id: BoundaryId, name: Name, change: ToolChange) -> Result<Command> {
    Ok(match change {
        ToolChange::Put(tool) => put_tool(id, name, tool)?,
        ToolChange::Remove => Command::RemoveTool { boundary: id, name },
        ToolChange::PutKey(key) => put_tool_key(handle, id, name, key)?,
        ToolChange::RemoveKey => {
            let change = BoundaryChange::RemoveToolKey(name);
            Command::Boundary { id, change }
        }
    })
}

/// The calls of a tool with other prices would each cost the most that they may.
fn put_tool(boundary: BoundaryId, name: Name, tool: Tool) -> Result<Command> {
    if !has_known_prices(&tool) {
        let message = format!("the only price list is \"{PRICE_LIST}\"");
        return Err(Problem::new(Code::BadTool, message).into());
    }
    Ok(Command::PutTool {
        boundary,
        name,
        tool,
    })
}

fn person(boundary: BoundaryId, change: PersonChange) -> Command {
    match change {
        PersonChange::Add { name, rights, key } => {
            let (NewKey::Drawn(key) | NewKey::Theirs(key)) = key;
            let rights = rights.into_iter().collect();
            Command::AddPerson {
                boundary,
                person: Person { name, key, rights },
            }
        }
        PersonChange::Remove(number) => Command::RemovePerson {
            person: Caller {
                home: boundary,
                number,
            },
        },
    }
}

/// The code gets it as if the provider had answered so.
fn evidence(finding: Finding) -> Evidence {
    match finding {
        Finding::Happened { answer, cost } => {
            let response = Response {
                status: 200,
                headers: Vec::new(),
                body: answer.into_bytes(),
            };
            Evidence::Answered {
                answer: Answer::Response(response).encode(),
                cost,
            }
        }
        Finding::DidNotHappen { cost } => Evidence::NotDone { cost },
    }
}

fn find_door(
    rows: &dyn Rows,
    visitor: &Visitor,
    at: &Named,
    door: Door,
) -> Result<colossal_core::Door> {
    // Whoever may not turn its locks doesn't learn who is inside.
    visitor.find_inside(rows, Right::Rule, &at.path)?;
    let member = |part: Part| -> Result<Place> {
        let place = step(rows, at.place, &part)?;
        place.ok_or_else(|| refused(Refusal::NotInside, &at.path.with(part), &Name::default()))
    };
    Ok(match door {
        Door::Among => colossal_core::Door::Among,
        Door::Between { from, to } => colossal_core::Door::Between {
            from: member(from)?,
            to: member(to)?,
        },
        Door::Out(from) => colossal_core::Door::Out(member(from)?),
        Door::In { to, from: None } => colossal_core::Door::In(member(to)?),
        Door::In {
            to,
            from: Some(from),
        } => colossal_core::Door::InFrom {
            from: visitor.find_inside(rows, Right::Rule, &from)?.place,
            to: member(to)?,
        },
    })
}

#[cfg(test)]
mod tests {
    use colossal_core::testing::scripts::provider;
    use colossal_core::{Lock, Money, Price};

    use super::super::visitor::Stop;
    use super::*;

    #[test]
    fn a_door_can_not_name_places_by_their_numbers() {
        let boundary = Caller::FIRST.home;
        let door = colossal_core::Door::Among;
        let lock = Lock::Open;
        let wrong = change_of(boundary, BoundaryChange::Lock { door, lock });
        let Err(Stop::Problem(problem)) = wrong else {
            panic!("{wrong:?}");
        };
        assert_eq!(problem.code, Code::BadRequest);
        assert!(change_of(boundary, BoundaryChange::Pause).is_ok());
    }
    #[test]
    fn a_tool_goes_by_prices_that_are_known() {
        let put = |price| {
            let tool = Tool {
                price,
                ..provider()
            };
            put_tool(Caller::FIRST.home, "model".into(), tool)
        };
        let list = |name: &str| Price::List {
            name: name.into(),
            worst: Money(5),
        };
        assert!(put(Price::Fixed(Money(5))).is_ok());
        assert!(put(list(PRICE_LIST)).is_ok());
        let Err(Stop::Problem(problem)) = put(list("anthropic")) else {
            panic!("nobody knows its prices");
        };
        assert_eq!(problem.code, Code::BadTool);
    }
}
