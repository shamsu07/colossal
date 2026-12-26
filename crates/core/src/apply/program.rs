//! Bringing, changing and removing programs, and counting who has them.

use std::io;

use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::event::length;
use crate::ids::{AgentRef, BoundaryId, CodeVersion, Digest, Name, Place};
use crate::key::{Key, Section};
use crate::limits;
use crate::program::{Program, ProgramRef, Version, find_program};
use crate::rows::{ROW, Rows, read};
use crate::state;
use crate::task::{Due, Task};

impl Changes<'_> {
    /// Makes a program, or gives it another version. That is current from now on.
    pub(super) fn put_program(
        &mut self,
        program: &ProgramRef,
        start: Digest,
        text: Vec<u8>,
    ) -> Result<()> {
        let boundary = program.boundary;
        self.boundary(boundary)?;
        if !program.name.is_proper() {
            return Err(Refusal::BadName.into());
        }
        if length(&text) > limits::PROGRAM {
            return Err(Refusal::TooLarge.into());
        }
        let more = 3 * ROW + length(program.name.0.as_bytes()) + length(&text);
        if let Some(level) = self.crowded(Place::Boundary(boundary), more)? {
            return Err(Refusal::NoRoom(level).into());
        }
        let code = CodeVersion(self.number.0);
        let version = Version {
            program: program.name.clone(),
            start,
            goes: None,
        };
        self.write(Key::Boundary(boundary, Section::Version(code)), version)?;
        self.write(Key::Boundary(boundary, Section::Text(code)), text)?;
        let before: Option<Program> = read(self, &program.key())?;
        if let Some(before) = before {
            self.retire(boundary, before.current)?;
        }
        let agents = before.map_or(0, |before| before.agents);
        let current = code;
        Ok(self.write(program.key(), Program { current, agents })?)
    }

    /// Goes back to an earlier version, or forth again.
    pub(super) fn use_version(&mut self, program: &ProgramRef, code: CodeVersion) -> Result<()> {
        let boundary = program.boundary;
        self.boundary(boundary)?;
        let before: Program = read(self, &program.key())?.ok_or(Refusal::NoProgram)?;
        let key = Key::Boundary(boundary, Section::Version(code));
        let version: Option<Version> = read(self, &key)?;
        if version.is_none_or(|version| version.program != program.name) {
            return Err(Refusal::NoVersion.into());
        }
        self.retire(boundary, before.current)?;
        self.update(key, |version: &mut Version| version.goes = None)?;
        Ok(self.update(program.key(), |program: &mut Program| {
            program.current = code;
        })?)
    }

    /// Turns that were begun with it while an agent had it may still be open, so its versions go as
    /// always.
    pub(super) fn remove_program(&mut self, program: &ProgramRef) -> Result<()> {
        self.boundary(program.boundary)?;
        let content: Program = read(self, &program.key())?.ok_or(Refusal::NoProgram)?;
        if content.agents > 0 {
            return Err(Refusal::ProgramInUse.into());
        }
        self.retire(program.boundary, content.current)?;
        Ok(self.delete(&program.key())?)
    }

    /// This version is no longer current, and goes after a while.
    fn retire(&mut self, boundary: BoundaryId, code: CodeVersion) -> io::Result<()> {
        let goes = self.now.after(limits::VERSION);
        let key = Key::Boundary(boundary, Section::Version(code));
        self.update(key, |version: &mut Version| version.goes = Some(goes))?;
        let task = Task::Wake(goes, Due::DropVersion(boundary, code));
        self.write(Key::Task(task), ())
    }

    /// Deletes a version whose time has come. It may have been current again since this was planned.
    pub(super) fn drop_version(
        &mut self,
        boundary: BoundaryId,
        code: CodeVersion,
    ) -> io::Result<()> {
        let key = Key::Boundary(boundary, Section::Version(code));
        let version: Option<Version> = read(self, &key)?;
        let goes = version.and_then(|version| version.goes);
        if goes.is_none_or(|goes| goes > self.now) {
            return Ok(());
        }
        self.delete(&key)?;
        self.delete(&Key::Boundary(boundary, Section::Text(code)))
    }

    /// Gives an agent another program from its next turn on.
    pub(super) fn change_program(&mut self, agent: AgentRef, name: &Name) -> Result<()> {
        let head = state::agent(self, agent)?;
        let found = find_program(self, head.boundary, name)?;
        let (program, _) = found.ok_or(Refusal::NoProgram)?;
        self.count_agent(&program, |agents| agents + 1)?;
        self.count_agent(&head.program, |agents| agents - 1)?;
        Ok(self.update_agent(agent, |agent| agent.program = program)?)
    }

    pub(super) fn count_agent(
        &mut self,
        program: &ProgramRef,
        change: impl FnOnce(u64) -> u64,
    ) -> io::Result<()> {
        self.update(program.key(), |program: &mut Program| {
            program.agents = change(program.agents);
        })
    }
}
