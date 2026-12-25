//! Programs: what agents run. The record that added one is its version.

use std::io;

use serde::{Deserialize, Serialize};

use crate::ids::{BoundaryId, CodeVersion, Digest};
use crate::key::{Key, Section};
use crate::rows::{Rows, read};
use crate::state;

/// Agents of its boundary and of those inside may run it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Program {
    /// The hash of the machine's start that was made of its text.
    pub start: Digest,
    /// How many agents run it, in an open turn or from the next one on.
    pub users: u64,
}

/// The programs that an agent keeps from being removed.
pub(crate) type Used = [Option<CodeVersion>; 2];

/// The program as an agent in `boundary` may run it, and whose it is.
pub fn program(
    rows: &dyn Rows,
    boundary: BoundaryId,
    code: CodeVersion,
) -> io::Result<Option<(BoundaryId, Program)>> {
    for (level, _) in state::levels(rows, boundary)? {
        if let Some(program) = read(rows, &Key::Boundary(level, Section::Program(code)))? {
            return Ok(Some((level, program)));
        }
    }
    Ok(None)
}

/// What a program of `boundary` was made of.
pub fn program_text(
    rows: &dyn Rows,
    boundary: BoundaryId,
    code: CodeVersion,
) -> io::Result<Option<Vec<u8>>> {
    read(rows, &Key::Boundary(boundary, Section::Text(code)))
}
