//! Programs: what agents run.
//!
//! A program has a name and one or more versions, of which one is current. An agent keeps the name and
//! no version, so a single record brings a new version to all agents. Each turn begins with the current
//! one and stays on it. Nobody counts the turns on a version: once it isn't current it goes after a
//! while, and a turn that is still open on it ends.
//!
//! Whoever changes a program decides what its agents do with all that they see. So nothing from around
//! a private boundary runs in it, until its people take that in as a program of their own.

use std::io;

use serde::{Deserialize, Serialize};

use crate::agent::{Agent, Stage};
use crate::boundary::Privacy;
use crate::ids::{BoundaryId, CodeVersion, Digest, Name, Time};
use crate::key::{Key, Section};
use crate::rows::{Rows, read, read_known};
use crate::state;
use crate::tree;

/// Agents of its boundary and of those inside may have it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Program {
    /// What a turn that begins now runs.
    pub current: CodeVersion,
    /// How many living agents have it.
    pub agents: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Version {
    pub program: Name,
    /// The SHA-256 of its text, by which people know it again.
    pub text: Digest,
    pub build: Build,
    /// How often another engine has made it anew.
    pub rebuilt: u32,
    /// When it goes, unless it becomes current again. None while it is current.
    pub goes: Option<Time>,
}

/// What an engine makes of a program's text: the memory that each step begins with. Another engine
/// makes another one, so both have to be known where two machines compare theirs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Build {
    /// The hash of the engine and of what it loads before the program.
    pub engine: Digest,
    /// The hash of the memory.
    pub start: Digest,
}

/// A program, by the boundary that has it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProgramRef {
    pub boundary: BoundaryId,
    pub name: Name,
}

impl ProgramRef {
    pub(crate) fn key(&self) -> Key {
        Key::Boundary(self.boundary, Section::Program(self.name.clone()))
    }
}

/// The program that an agent in `boundary` gets under this name: that of the nearest boundary with one.
pub fn find_program(
    rows: &dyn Rows,
    boundary: BoundaryId,
    name: &Name,
) -> io::Result<Option<(ProgramRef, Program)>> {
    for boundary in sources(rows, boundary)? {
        let name = name.clone();
        let program = ProgramRef { boundary, name };
        if let Some(content) = read(rows, &program.key())? {
            return Ok(Some((program, content)));
        }
    }
    Ok(None)
}

/// The program that the people of a private boundary can take in under this name, from around it.
pub fn offered_program(
    rows: &dyn Rows,
    boundary: BoundaryId,
    name: &Name,
) -> io::Result<Option<(ProgramRef, Program)>> {
    let mut sources = sources(rows, boundary)?;
    let wall = sources.pop().expect("a boundary is its own source");
    match tree::boundary(rows, wall)?.parent {
        Some(around) => find_program(rows, around, name),
        None => Ok(None),
    }
}

/// A version that an agent in `boundary` runs, and whose it is. None if it is gone, or behind a wall
/// that became private.
pub fn find_version(
    rows: &dyn Rows,
    boundary: BoundaryId,
    code: CodeVersion,
) -> io::Result<Option<(BoundaryId, Version)>> {
    for source in sources(rows, boundary)? {
        if let Some(version) = read(rows, &Key::Boundary(source, Section::Version(code)))? {
            return Ok(Some((source, version)));
        }
    }
    Ok(None)
}

/// Whose programs run in this boundary: its own, and those of all around it, up to the nearest private
/// one.
fn sources(rows: &dyn Rows, boundary: BoundaryId) -> io::Result<Vec<BoundaryId>> {
    let mut sources = Vec::new();
    for (id, boundary) in state::boundaries(rows, boundary)? {
        sources.push(id);
        if boundary.privacy != Privacy::Shared {
            break;
        }
    }
    Ok(sources)
}

/// What a version of `boundary` was made of.
pub fn program_text(
    rows: &dyn Rows,
    boundary: BoundaryId,
    code: CodeVersion,
) -> io::Result<Option<Vec<u8>>> {
    read(rows, &Key::Boundary(boundary, Section::Text(code)))
}

/// What the agent's next step runs.
pub(crate) fn next_code(rows: &dyn Rows, agent: &Agent) -> io::Result<CodeVersion> {
    match agent.stage {
        Stage::Open(turn) => Ok(turn.code),
        Stage::Idle | Stage::Ended => {
            let program: Program = read_known(rows, &agent.program.key())?;
            Ok(program.current)
        }
    }
}

/// How often the version that the agent's next step runs has been made anew.
pub(crate) fn times_rebuilt(rows: &dyn Rows, agent: &Agent) -> io::Result<u32> {
    let version = find_version(rows, agent.boundary, next_code(rows, agent)?)?;
    Ok(version.map_or(0, |(_, version)| version.rebuilt))
}

/// Whether the version is gone that the agent's open turn runs.
pub(crate) fn is_outdated(rows: &dyn Rows, agent: &Agent) -> io::Result<bool> {
    match agent.stage {
        Stage::Open(turn) => Ok(find_version(rows, agent.boundary, turn.code)?.is_none()),
        Stage::Idle | Stage::Ended => Ok(false),
    }
}
