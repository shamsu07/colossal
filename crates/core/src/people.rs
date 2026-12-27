//! People and programs outside: what each may do, and where.
//!
//! Everyone is at home in one boundary, and has their rights there and in everything inside, up to
//! the next private boundary. What is behind that isn't there for them. The outer side of a wall
//! belongs to those around it, so nobody decides about the boundary that they are at home in.

use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::agent::Agent;
use crate::boundary::{Boundary, Privacy};
use crate::command::{AgentChange, BoundaryChange, Command};
use crate::error::{Refusal, Result};
use crate::ids::{AgentRef, BoundaryId, Caller, Digest, Name, Time};
use crate::key::{Key, Part, Section};
use crate::rows::{Rows, read};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Person {
    /// For other people, to know who did something.
    pub name: Name,
    /// The hash of a key that was drawn at random: [`Digest::of`].
    pub key: Digest,
    pub rights: BTreeSet<Right>,
}

/// None includes another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Right {
    /// See what is inside.
    Read,
    /// Write to agents and answer them, which includes making one to write to.
    Write,
    /// Stop what is inside and let it go on, and settle what the kernel can't.
    Operate,
    /// Programs, boundaries, and the end of agents.
    Build,
    /// Limits, tools, locks and people.
    Rule,
}

impl Right {
    pub const ALL: [Self; 5] = [
        Self::Read,
        Self::Write,
        Self::Operate,
        Self::Build,
        Self::Rule,
    ];
}

/// Someone's visit to a boundary that is shown to those above.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Look {
    /// When they have to say again that they look.
    pub until: Time,
}

/// Why someone may not do something.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Denied {
    /// Nobody has this key any more.
    NoPerson,
    /// For them there is no such boundary.
    Nothing,
    /// They may not do this anywhere.
    NoRight(Right),
    /// They know the boundary, but nobody above it may do this inside.
    Private,
}

impl Denied {
    fn refusal(self) -> Refusal {
        match self {
            Self::NoPerson => Refusal::NoPerson,
            Self::Nothing => Refusal::NoBoundary,
            Self::NoRight(right) => Refusal::NoRight(right),
            Self::Private => Refusal::Private,
        }
    }
}

impl Person {
    pub fn has_key(&self, key: &[u8]) -> bool {
        self.key == Digest::of(key)
    }
}

pub fn find_person(rows: &dyn Rows, caller: Caller) -> io::Result<Option<Person>> {
    let section = Section::Person(caller.number);
    read(rows, &Key::Boundary(caller.home, section))
}

/// Whether someone may do this inside a boundary at this time.
pub fn may(
    rows: &dyn Rows,
    caller: Caller,
    right: Right,
    inside: BoundaryId,
    now: Time,
) -> io::Result<Result<(), Denied>> {
    Ok(match check_person(rows, caller, right)? {
        Ok(()) => check_walls(rows, caller, right, inside, now)?,
        Err(denied) => Err(denied),
    })
}

fn check_person(rows: &dyn Rows, caller: Caller, right: Right) -> io::Result<Result<(), Denied>> {
    Ok(match find_person(rows, caller)? {
        Some(person) if person.rights.contains(&right) => Ok(()),
        Some(_) => Err(Denied::NoRight(right)),
        None => Err(Denied::NoPerson),
    })
}

/// Goes from the boundary outwards to the one where the caller is at home.
fn check_walls(
    rows: &dyn Rows,
    caller: Caller,
    right: Right,
    inside: BoundaryId,
    now: Time,
) -> io::Result<Result<(), Denied>> {
    let mut answer = Ok(());
    let mut next = inside;
    while next != caller.home {
        let boundary: Option<Arc<Boundary>> = read(rows, &Key::Boundary(next, Section::Head))?;
        let Some((boundary, around)) = boundary.and_then(|it| it.parent.map(|parent| (it, parent)))
        else {
            return Ok(Err(Denied::Nothing));
        };
        let is_open = match boundary.privacy {
            Privacy::Shared => true,
            Privacy::Private => false,
            Privacy::Shown => right == Right::Read && is_looking(rows, caller, next, now)?,
        };
        // They see this wall from outside, but not one that is behind it.
        if !is_open && next != inside {
            return Ok(Err(Denied::Nothing));
        }
        if !is_open {
            answer = Err(Denied::Private);
        }
        next = around;
    }
    Ok(answer)
}

fn is_looking(
    rows: &dyn Rows,
    caller: Caller,
    boundary: BoundaryId,
    now: Time,
) -> io::Result<bool> {
    let look: Option<Look> = read(rows, &Key::Boundary(boundary, Section::Look(caller)))?;
    Ok(look.is_some_and(|look| look.until > now))
}

/// Whether this command would be refused for who gives it. Whoever takes commands in can ask before
/// they go into the log. It is checked again when they are applied.
pub fn check_right(rows: &dyn Rows, caller: Caller, command: &Command, now: Time) -> Result<()> {
    let Some((right, subject)) = need(command) else {
        return Ok(());
    };
    check_person(rows, caller, right)?.map_err(Denied::refusal)?;
    let (inside, missing) = match subject {
        Subject::Inside(id) => (Some(id), Refusal::NoBoundary),
        Subject::Around(id) => (around(rows, id)?, Refusal::NoBoundary),
        Subject::Agent(agent) => (boundary_of(rows, agent)?, Refusal::NoAgent),
    };
    let Some(inside) = inside else {
        return Err(missing.into());
    };
    let answer = check_walls(rows, caller, right, inside, now)?;
    Ok(answer.map_err(|denied| match (denied, subject) {
        // Behind the wall, so they may not even know whether it is there.
        (Denied::Nothing, _) | (Denied::Private, Subject::Around(_) | Subject::Agent(_)) => missing,
        (Denied::Private | Denied::NoPerson | Denied::NoRight(_), _) => denied.refusal(),
    })?)
}

/// What a command is about.
#[derive(Clone, Copy)]
enum Subject {
    /// What is in a boundary, or its inner side.
    Inside(BoundaryId),
    /// A boundary's outer side, which belongs to those around it.
    Around(BoundaryId),
    Agent(AgentRef),
}

/// What a command takes, or None for the one that makes the first person.
fn need(command: &Command) -> Option<(Right, Subject)> {
    Some(match command {
        Command::Begin { .. } => return None,
        Command::MakeBoundary {
            parent: boundary, ..
        }
        | Command::PutProgram { boundary, .. }
        | Command::UseVersion { boundary, .. }
        | Command::TakeProgram { boundary, .. }
        | Command::RemoveProgram { boundary, .. } => (Right::Build, Subject::Inside(*boundary)),
        Command::PutTool { boundary, .. }
        | Command::RemoveTool { boundary, .. }
        | Command::AddPerson { boundary, .. } => (Right::Rule, Subject::Inside(*boundary)),
        Command::RemovePerson { person } => (Right::Rule, Subject::Inside(person.home)),
        Command::Look { boundary } => (Right::Read, Subject::Around(*boundary)),
        Command::MakeAgent { boundary, .. } | Command::Message { boundary, .. } => {
            (Right::Write, Subject::Inside(*boundary))
        }
        Command::Boundary { id, change } => match change {
            BoundaryChange::Limit(_)
            | BoundaryChange::Hand(_)
            | BoundaryChange::TakeBack(_)
            | BoundaryChange::OwnTools(_)
            | BoundaryChange::Entrust(_) => (Right::Rule, Subject::Around(*id)),
            BoundaryChange::Pause | BoundaryChange::Resume => {
                (Right::Operate, Subject::Around(*id))
            }
            BoundaryChange::Delete => (Right::Build, Subject::Around(*id)),
            BoundaryChange::Lock { .. }
            | BoundaryChange::Accept { .. }
            | BoundaryChange::Show
            | BoundaryChange::Hide
            | BoundaryChange::PutToolKey { .. }
            | BoundaryChange::RemoveToolKey(_) => (Right::Rule, Subject::Inside(*id)),
        },
        Command::Agent { agent, change } => {
            let right = match change {
                AgentChange::Limit(_) => Right::Rule,
                AgentChange::Program(_) | AgentChange::End => Right::Build,
                AgentChange::Hold | AgentChange::Resume | AgentChange::EndTurn(_) => Right::Operate,
            };
            (right, Subject::Agent(*agent))
        }
        Command::Answer { question, .. } => (Right::Write, Subject::Agent(question.agent)),
        Command::Decide(decision) => (Right::Operate, Subject::Agent(decision.call.agent)),
        Command::Settle { attempt, .. } => (Right::Operate, Subject::Agent(attempt.call.agent)),
    })
}

/// Where those are at home who decide about a boundary. Nobody is around the outermost, so its own
/// people do.
fn around(rows: &dyn Rows, id: BoundaryId) -> io::Result<Option<BoundaryId>> {
    let boundary: Option<Arc<Boundary>> = read(rows, &Key::Boundary(id, Section::Head))?;
    Ok(boundary.map(|boundary| boundary.parent.unwrap_or(id)))
}

fn boundary_of(rows: &dyn Rows, agent: AgentRef) -> io::Result<Option<BoundaryId>> {
    let agent: Option<Arc<Agent>> = read(rows, &Key::Agent(agent, Part::Head))?;
    Ok(agent.map(|agent| agent.boundary))
}
