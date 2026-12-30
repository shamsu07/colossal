//! Bringing, changing and removing programs, and counting who has them.

use std::io;

use crate::boundary::Boundary;
use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::event::length;
use crate::ids::{AgentRef, BoundaryId, CodeVersion, Digest, Name, Place};
use crate::key::{Key, Section};
use crate::limits;
use crate::program::{Build, Program, ProgramRef, Version, find_program, offered_program};
use crate::rows::{ROW, Rows, read, read_known};
use crate::state;
use crate::task::{Due, Task};

impl Changes<'_> {
    /// Makes a program, or gives it another version. That is current from now on. If the current one is
    /// the same, nothing changes.
    pub(super) fn put_program(
        &mut self,
        program: &ProgramRef,
        build: Build,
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
        let before: Option<Program> = read(self, &program.key())?;
        let digest = Digest::of(&text);
        if let Some(before) = before {
            let key = Key::Boundary(boundary, Section::Version(before.current));
            let version: Version = read_known(self, &key)?;
            if (version.text, version.build) == (digest, build) {
                return Ok(());
            }
        }
        let more = 3 * ROW + length(program.name.0.as_bytes()) + length(&text);
        if let Some(level) = self.crowded(Place::Boundary(boundary), more)? {
            return Err(Refusal::NoRoom(level).into());
        }
        let code = CodeVersion(self.number.0);
        let version = Version {
            program: program.name.clone(),
            text: digest,
            build,
            rebuilt: 0,
            goes: None,
        };
        self.write(Key::Boundary(boundary, Section::Version(code)), version)?;
        self.write(Key::Boundary(boundary, Section::Text(code)), text)?;
        if let Some(before) = before {
            self.retire(boundary, before.current)?;
        }
        let agents = before.map_or(0, |before| before.agents);
        let current = code;
        Ok(self.write(program.key(), Program { current, agents })?)
    }

    /// Another engine has made this version anew.
    pub(super) fn rebuild(
        &mut self,
        boundary: BoundaryId,
        code: CodeVersion,
        build: Build,
    ) -> Result<()> {
        let key = Key::Boundary(boundary, Section::Version(code));
        let version: Version = read(self, &key)?.ok_or(Refusal::NoVersion)?;
        if version.build == build {
            return Ok(());
        }
        Ok(self.update(key, |version: &mut Version| {
            version.build = build;
            version.rebuilt = version.rebuilt.wrapping_add(1);
        })?)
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

    /// Takes in a program from around a private boundary, or its new version. `code` is what its people
    /// agreed to.
    pub(super) fn take_program(
        &mut self,
        boundary: BoundaryId,
        name: Name,
        code: CodeVersion,
    ) -> Result<()> {
        self.boundary(boundary)?;
        let offered = offered_program(self, boundary, &name)?;
        let (from, offered) = offered.ok_or(Refusal::NoProgram)?;
        if offered.current != code {
            return Err(Refusal::NoVersion.into());
        }
        let version = Key::Boundary(from.boundary, Section::Version(code));
        let build = read_known::<Version>(self, &version)?.build;
        let text = read_known(self, &Key::Boundary(from.boundary, Section::Text(code)))?;
        self.put_program(&ProgramRef { boundary, name }, build, text)
    }

    /// Gives an agent another program from its next turn on.
    pub(super) fn change_program(&mut self, agent: AgentRef, name: &Name) -> Result<()> {
        let head = state::agent(self, agent)?;
        let found = find_program(self, head.boundary, name)?;
        let (program, _) = found.ok_or(Refusal::NoProgram)?;
        self.count_agent(head.boundary, &program, |agents| agents + 1)?;
        self.count_agent(head.boundary, &head.program, |agents| agents - 1)?;
        Ok(self.update_agent(agent, |agent| agent.program = program)?)
    }

    /// Counts an agent of `boundary` at its program, and at every boundary that this comes into.
    pub(super) fn count_agent(
        &mut self,
        boundary: BoundaryId,
        program: &ProgramRef,
        change: fn(u64) -> u64,
    ) -> io::Result<()> {
        self.update(program.key(), |program: &mut Program| {
            program.agents = change(program.agents);
        })?;
        let around = state::boundaries(self, boundary)?.into_iter();
        for (id, _) in around.take_while(|(id, _)| *id != program.boundary) {
            let key = Key::Boundary(id, Section::Head);
            self.update(key, |boundary: &mut Boundary| {
                boundary.borrowers = change(boundary.borrowers);
            })?;
        }
        Ok(())
    }
}
