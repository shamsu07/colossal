//! Adding and removing programs, and counting who runs them.

use std::io;

use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::event::length;
use crate::ids::{BoundaryId, CodeVersion, Digest, Place};
use crate::key::{Key, Section};
use crate::limits;
use crate::program::{Program, program};
use crate::rows::{ROW, Rows, damaged, read};

/// The programs that an agent keeps from being removed.
pub(crate) type Used = [Option<CodeVersion>; 2];

impl Changes<'_> {
    pub(super) fn add_program(
        &mut self,
        boundary: BoundaryId,
        start: Digest,
        text: Vec<u8>,
    ) -> Result<()> {
        self.boundary(boundary)?;
        if length(&text) > limits::PROGRAM {
            return Err(Refusal::TooLarge.into());
        }
        if let Some(level) = self.crowded(Place::Boundary(boundary), 2 * ROW + length(&text))? {
            return Err(Refusal::NoRoom(level).into());
        }
        let code = CodeVersion(self.number.0);
        let program = Program { start, users: 0 };
        self.write(Key::Boundary(boundary, Section::Program(code)), program)?;
        Ok(self.write(Key::Boundary(boundary, Section::Text(code)), text)?)
    }

    pub(super) fn remove_program(&mut self, boundary: BoundaryId, code: CodeVersion) -> Result<()> {
        let key = Key::Boundary(boundary, Section::Program(code));
        let program: Program = read(self, &key)?.ok_or(Refusal::NoProgram)?;
        if program.users > 0 {
            return Err(Refusal::ProgramInUse.into());
        }
        self.delete(&key)?;
        Ok(self.delete(&Key::Boundary(boundary, Section::Text(code)))?)
    }

    /// Whether agents in `boundary` may run it.
    pub(super) fn has_program(&self, boundary: BoundaryId, code: CodeVersion) -> io::Result<bool> {
        Ok(program(self, boundary, code)?.is_some())
    }

    /// An agent in `boundary` goes from one set of programs to the other.
    pub(crate) fn count_users(
        &mut self,
        boundary: BoundaryId,
        before: Used,
        after: Used,
    ) -> io::Result<()> {
        let only_in = |these: Used, those: Used| {
            these
                .into_iter()
                .flatten()
                .filter(move |code| !those.contains(&Some(*code)))
        };
        for code in only_in(after, before) {
            self.update_program(boundary, code, |users| users + 1)?;
        }
        for code in only_in(before, after) {
            self.update_program(boundary, code, |users| users - 1)?;
        }
        Ok(())
    }

    fn update_program(
        &mut self,
        boundary: BoundaryId,
        code: CodeVersion,
        change: impl FnOnce(u64) -> u64,
    ) -> io::Result<()> {
        let (level, mut program) =
            program(self, boundary, code)?.ok_or_else(|| damaged("a program in use is missing"))?;
        program.users = change(program.users);
        self.write(Key::Boundary(level, Section::Program(code)), program)
    }
}
