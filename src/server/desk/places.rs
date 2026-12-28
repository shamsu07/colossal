//! What someone sees of boundaries, and of what they hold but for agents.

use std::collections::BTreeMap;

use colossal_core::{
    Agent, Boundary, BoundaryId, CodeVersion, Handed, Key, Life, Lock, Name, Part, Place, Privacy,
    Program, RecordNumber, Row, Rows, Section, Time, named_tool, offered_program, offered_tool,
};
use colossal_door::view::{self, BoundaryState, Member};
use colossal_door::{Code, Hash, Path, Problem};

use super::agents::bad_cursor;
use super::pages::{after, page};
use super::visitor::{Named, Result, part, path_to, read};

pub(crate) fn boundary(
    rows: &dyn Rows,
    id: BoundaryId,
    around: &Path,
    now: Time,
) -> Result<view::Boundary> {
    let head: Boundary = read(rows, &Key::Boundary(id, Section::Head))?;
    Ok(view::Boundary {
        name: head.name.0,
        place: around.to_string(),
        state: match head.life {
            Life::Running => BoundaryState::Running,
            Life::Paused => BoundaryState::Paused,
            Life::Ending { .. } => BoundaryState::Ending,
        },
        privacy: match head.privacy {
            Privacy::Shared => view::Privacy::Shared,
            Privacy::Private => view::Privacy::Private,
            Privacy::Shown => view::Privacy::Shown,
        },
        // Those in the outermost always may.
        own_tools: head.parent.is_none() || head.own_tools == Lock::Open,
        agents: head.budget.agents,
        bytes: head.budget.bytes,
        spent: view::Spent::of(&head.budget, now),
        limits: head.budget.limits.into(),
    })
}

/// The boundaries directly inside a place, by their names.
pub(crate) fn boundaries(
    rows: &dyn Rows,
    inside: &Named,
    (cursor, limit): (Option<&str>, u32),
    now: Time,
) -> Result<view::Page<view::Boundary>> {
    let first = Name(after(cursor));
    let keys = match inside.place {
        Place::Boundary(id) => {
            let end = Section::Member(Place::Boundary(BoundaryId::OUTERMOST));
            Key::Boundary(id, Section::Boundary(first))..Key::Boundary(id, end)
        }
        Place::Agent(id) => {
            let end = Box::new(colossal_core::Door::Among);
            let end = Part::Door(Place::Boundary(BoundaryId::OUTERMOST), end);
            Key::Agent(id, Part::Boundary(first))..Key::Agent(id, end)
        }
    };
    let cursor = |key: &Key| match key {
        Key::Boundary(_, Section::Boundary(name)) | Key::Agent(_, Part::Boundary(name)) => {
            name.0.clone()
        }
        _ => String::new(),
    };
    page(rows, keys, limit, cursor, |_, row| match row {
        Row::Made(id)
            if colossal_core::around(rows, Place::Boundary(id))? == Some(inside.place) =>
        {
            boundary(rows, id, &inside.path, now).map(Some)
        }
        _ => Ok(None),
    })
}

pub(crate) fn programs(
    rows: &dyn Rows,
    boundary: BoundaryId,
    (cursor, limit): (Option<&str>, u32),
) -> Result<view::Page<view::Program>> {
    let first = Section::Program(Name(after(cursor)));
    let end = Section::Version(CodeVersion(0));
    let keys = Key::Boundary(boundary, first)..Key::Boundary(boundary, end);
    page(rows, keys, limit, name_in, |key, row| match row {
        Row::Program(program) => Ok(Some(view_program(name_in(key), program))),
        _ => Ok(None),
    })
}

fn view_program(name: String, program: Program) -> view::Program {
    view::Program {
        name,
        version: program.current.0,
        agents: program.agents,
    }
}

fn name_in(key: &Key) -> String {
    match key {
        Key::Boundary(_, Section::Program(name)) => name.0.clone(),
        _ => String::new(),
    }
}

/// A program of this boundary itself, with its versions.
pub(crate) fn program(
    rows: &dyn Rows,
    inside: (BoundaryId, &Path),
    name: Name,
) -> Result<view::Versions> {
    let (boundary, path) = inside;
    let key = Key::Boundary(boundary, Section::Program(name.clone()));
    let Some(Row::Program(program)) = rows.get(&key)? else {
        return Err(missing(Code::NoProgram, "program", path, &name).into());
    };
    let first = Key::Boundary(boundary, Section::Version(CodeVersion(0)));
    let end = Key::Boundary(boundary, Section::Text(CodeVersion(0)));
    let mut versions = Vec::new();
    for row in rows.scan(&first..&end) {
        if let (Key::Boundary(_, Section::Version(code)), Row::Version(version)) = row?
            && version.program == name
        {
            versions.push(view::Version {
                version: code.0,
                sha256: Hash(version.text),
                goes: version.goes.map(|goes| goes.0),
            });
        }
    }
    Ok(view::Versions {
        program: view_program(name.0, program),
        versions,
    })
}

pub(crate) fn offered(
    rows: &dyn Rows,
    (boundary, path): (BoundaryId, &Path),
    name: Name,
) -> Result<view::Offered> {
    match offered_program(rows, boundary, &name)? {
        Some((_, program)) => Ok(view::Offered {
            name: name.0,
            version: program.current.0,
        }),
        None => Err(missing(Code::NoProgram, "program", path, &name).into()),
    }
}

/// A boundary has at most a hundred.
pub(crate) fn tools(rows: &dyn Rows, boundary: BoundaryId) -> Result<view::Tools> {
    let first = Key::Boundary(boundary, Section::Tool(Name::default()));
    let end = Key::Boundary(boundary, Section::Person(RecordNumber(0)));
    let (mut tools, mut handed) = (BTreeMap::new(), BTreeMap::new());
    for row in rows.scan(&first..&end) {
        match row? {
            (Key::Boundary(_, Section::Tool(name)), Row::Tool(own)) => {
                tools.insert(name.0, own.tool.into());
            }
            (Key::Boundary(_, Section::Handed(name)), Row::Handed(row)) => {
                let tool = handed_tool(rows, boundary, &name, row)?;
                handed.insert(name.0, tool);
            }
            (key, _) => return Err(std::io::Error::other(format!("{key:?} is no tool")).into()),
        }
    }
    Ok(view::Tools { tools, handed })
}

fn handed_tool(
    rows: &dyn Rows,
    boundary: BoundaryId,
    name: &Name,
    Handed { accepted }: Handed,
) -> Result<view::Handed> {
    let (tool, why_not) = match named_tool(rows, boundary, name)? {
        Ok(found) => (Some(found.tool.into()), None),
        Err(why_not) => (None, Some(why_not.to_string())),
    };
    let head: Boundary = read(rows, &Key::Boundary(boundary, Section::Head))?;
    let offered = match head.privacy {
        Privacy::Shared => None,
        Privacy::Private | Privacy::Shown => offered_tool(rows, boundary, name)?.ok(),
    };
    Ok(view::Handed {
        tool,
        why_not,
        offered: offered
            .filter(|line| accepted.as_ref() != Some(line))
            .map(view::Line::from),
    })
}

pub(crate) fn tool(
    rows: &dyn Rows,
    inside: (BoundaryId, &Path),
    name: &Name,
) -> Result<view::Tool> {
    let key = Key::Boundary(inside.0, Section::Tool(name.clone()));
    match rows.get(&key)? {
        Some(Row::Tool(own)) => Ok(own.tool.into()),
        Some(_) | None => Err(missing(Code::NoTool, "tool", inside.1, name).into()),
    }
}

fn missing(code: Code, what: &str, path: &Path, name: &Name) -> Problem {
    Problem {
        place: Some(path.clone()),
        ..Problem::new(code, format!("no such {what}: {}", name.0))
    }
}

pub(crate) fn people(
    rows: &dyn Rows,
    boundary: BoundaryId,
    (cursor, limit): (Option<&str>, u32),
) -> Result<view::Page<view::Person>> {
    let last: Option<u64> = cursor
        .map(str::parse)
        .transpose()
        .map_err(|_| bad_cursor())?;
    let first = RecordNumber(last.map_or(0, |last| last.saturating_add(1)));
    let end = Section::Boundary(Name::default());
    let keys = Key::Boundary(boundary, Section::Person(first))..Key::Boundary(boundary, end);
    let number = |key: &Key| match key {
        Key::Boundary(_, Section::Person(number)) => number.0,
        _ => 0,
    };
    let cursor = |key: &Key| number(key).to_string();
    page(rows, keys, limit, cursor, |key, row| match row {
        Row::Person(person) => Ok(Some(view::Person {
            person: number(key),
            name: person.name.0,
            rights: person.rights.into_iter().collect(),
        })),
        _ => Ok(None),
    })
}

/// The doors that are open in a place, at most a thousand.
pub(crate) fn doors(rows: &dyn Rows, home: BoundaryId, place: Place) -> Result<view::Doors> {
    let (among, keys) = match place {
        Place::Boundary(id) => {
            let next = BoundaryId(id.0 + 1);
            let head: Boundary = read(rows, &Key::Boundary(id, Section::Head))?;
            let first = Key::Boundary(
                id,
                Section::Door(FIRST, Box::new(colossal_core::Door::Among)),
            );
            (head.among, first..Key::Boundary(next, Section::Head))
        }
        Place::Agent(id) => {
            let head: Agent = read(rows, &Key::Agent(id, Part::Head))?;
            let first = Key::Agent(id, Part::Door(FIRST, Box::new(colossal_core::Door::Among)));
            let end = Part::Step(colossal_core::TurnNumber(0), colossal_core::StepNumber(0));
            (head.among, first..Key::Agent(id, end))
        }
    };
    let mut open = Vec::new();
    if among == Lock::Open {
        open.push(view::Door::Among);
    }
    for row in rows.scan(&keys.start..&keys.end).take(1_000) {
        let (Key::Boundary(_, Section::Door(member, door))
        | Key::Agent(_, Part::Door(member, door))) = row?.0
        else {
            continue;
        };
        open.extend(view_door(rows, home, member, *door)?);
    }
    Ok(view::Doors { open })
}

const FIRST: Place = Place::Boundary(BoundaryId::OUTERMOST);

/// A door between two has a row with each, and is shown with the first.
fn view_door(
    rows: &dyn Rows,
    home: BoundaryId,
    member: Place,
    door: colossal_core::Door,
) -> Result<Option<view::Door>> {
    let name = |place| -> Result<Member> { Ok(Member(part(rows, place)?)) };
    Ok(match door {
        colossal_core::Door::Among => Some(view::Door::Among),
        colossal_core::Door::Between { from, .. } if from != member => None,
        colossal_core::Door::Between { from, to } => Some(view::Door::Between {
            from: name(from)?,
            to: name(to)?,
        }),
        colossal_core::Door::Out(from) => Some(view::Door::Out { from: name(from)? }),
        colossal_core::Door::In(to) => Some(view::Door::In {
            to: name(to)?,
            from: None,
        }),
        colossal_core::Door::InFrom { from, to } => {
            // Something further out, for which they have no name.
            let outside = || "..".to_owned();
            let from = path_to(rows, home, from)?.map_or_else(outside, |path| path.to_string());
            Some(view::Door::In {
                to: name(to)?,
                from: Some(from),
            })
        }
    })
}
