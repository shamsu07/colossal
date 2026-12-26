//! Programs: what agents run.
//!
//! A program has a name and one or more versions, of which one is current. An agent keeps the name and
//! no version, so a single record brings a new version to all agents. Each turn begins with the current
//! one and stays on it. Nobody counts the turns on a version: once it isn't current it goes after a
//! while, and a turn that is still open on it ends.

use std::io;

use serde::{Deserialize, Serialize};

use crate::agent::{Agent, Stage};
use crate::ids::{BoundaryId, CodeVersion, Digest, Name, Time};
use crate::key::{Key, Section};
use crate::rows::{Rows, read, read_known};
use crate::state;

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
    /// The hash of the machine's start that was made of its text.
    pub start: Digest,
    /// When it goes, unless it becomes current again. None while it is current.
    pub goes: Option<Time>,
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
    for (boundary, _) in state::boundaries(rows, boundary)? {
        let name = name.clone();
        let program = ProgramRef { boundary, name };
        if let Some(content) = read(rows, &program.key())? {
            return Ok(Some((program, content)));
        }
    }
    Ok(None)
}

/// A version that an agent in `boundary` runs, and whose it is. None if it is gone.
pub fn find_version(
    rows: &dyn Rows,
    boundary: BoundaryId,
    code: CodeVersion,
) -> io::Result<Option<(BoundaryId, Version)>> {
    for (level, _) in state::boundaries(rows, boundary)? {
        if let Some(version) = read(rows, &Key::Boundary(level, Section::Version(code)))? {
            return Ok(Some((level, version)));
        }
    }
    Ok(None)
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

/// Whether the version is gone that the agent's open turn runs.
pub(crate) fn is_outdated(rows: &dyn Rows, agent: &Agent) -> io::Result<bool> {
    match agent.stage {
        Stage::Open(turn) => Ok(find_version(rows, agent.boundary, turn.code)?.is_none()),
        Stage::Idle | Stage::Ended => Ok(false),
    }
}
