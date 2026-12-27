//! What someone wants changed, as a command of the core. The names in it are looked up before the
//! command goes into the log, and the core checks again whether its giver may do it.

use colossal_core::{
    AgentChange, BoundaryChange, BoundaryId, Caller, Command, Decision, Digest, Evidence, Name,
    NewAgent, Person, Place, Refusal, Request, Right, Rows, check_right,
};
use colossal_door::{
    About, CallChange, CallId, Change, Door, Finding, NewKey, Part, Path, PersonChange, Problem,
    ProgramChange, RequestName, ToolChange, ToolSecret,
};
use colossal_gateway::{Answer, Response};
use colossal_node::Submission;

use super::questions::own_boundary;
use super::visitor::{Named, Result, Visitor, find_agent, refuse, refused, step};

/// A change with everything that is known before it is made.
pub(crate) enum Plan {
    Submit {
        submission: Box<Submission>,
        about: About,
        then: Then,
    },
    /// The core knows no keys of tools yet, so the desk keeps them. None removes it.
    ToolKey(BoundaryId, Name, Option<ToolSecret>),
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

pub(crate) fn plan(
    rows: &dyn Rows,
    visitor: &Visitor,
    path: Path,
    (id, change): (RequestName, Change),
) -> Result<Plan> {
    let digest = digest(&path, &change);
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
    let command = match wanted(rows, visitor, &at, change)? {
        Wanted::Command(command) => command,
        Wanted::ToolKey(boundary, name, key) => return Ok(Plan::ToolKey(boundary, name, key)),
    };
    match check_right(rows, visitor.caller, &command, visitor.now) {
        Ok(()) => {}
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
            return Err(refuse(rows, visitor.caller, refusal, &about));
        }
        Err(colossal_core::Error::Rows(error)) => return Err(error.into()),
    }
    let request = Request {
        caller: visitor.caller,
        id: id.id(),
        digest,
    };
    Ok(Plan::Submit {
        submission: Box::new(Submission { request, command }),
        about,
        then,
    })
}

/// Of all that was asked for, but not of a key that the door draws anew each time.
fn digest(path: &Path, change: &Change) -> Digest {
    let mut change = change.clone();
    if let Change::Person(PersonChange::Add {
        key: NewKey::Drawn(hash),
        ..
    }) = &mut change
    {
        *hash = Digest([0; 32]);
    }
    let bytes = postcard::to_allocvec(&(path, change)).expect("our own types can be written");
    Digest::of(&bytes)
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

enum Wanted {
    Command(Command),
    ToolKey(BoundaryId, Name, Option<ToolSecret>),
}

fn wanted(rows: &dyn Rows, visitor: &Visitor, at: &Named, change: Change) -> Result<Wanted> {
    let boundary = || own_boundary(at);
    Ok(Wanted::Command(match change {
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
        Change::Tool(name, change) => {
            // The core doesn't check it for a key.
            visitor.find_inside(rows, Right::Rule, &at.path)?;
            return Ok(tool(boundary()?, name, change));
        }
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
    }))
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
    if let BoundaryChange::Lock { .. } = change {
        // Its places have no names, so only a door that isn't ours any more says this.
        return Err(Problem::bad_request("a lock is turned with the names of a door").into());
    }
    Ok(Command::Boundary { id, change })
}

fn program(boundary: BoundaryId, name: Name, change: ProgramChange) -> Command {
    match change {
        ProgramChange::Put(text) => Command::PutProgram {
            boundary,
            name,
            // It is made of the text once that is known to be allowed.
            start: Digest([0; 32]),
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

fn tool(boundary: BoundaryId, name: Name, change: ToolChange) -> Wanted {
    Wanted::Command(match change {
        ToolChange::Put(tool) => Command::PutTool {
            boundary,
            name,
            tool,
        },
        ToolChange::Remove => Command::RemoveTool { boundary, name },
        ToolChange::PutKey(key) => return Wanted::ToolKey(boundary, name, Some(key)),
        ToolChange::RemoveKey => return Wanted::ToolKey(boundary, name, None),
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
    use colossal_core::Lock;
    use colossal_door::Code;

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
}
