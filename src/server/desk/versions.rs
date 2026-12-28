//! The versions of a program. A boundary keeps those of all its programs together, by age, so there may be
//! any number of others between them. Each read goes through a part, and the next one waits for its turn.

use std::collections::VecDeque;

use colossal_core::{BoundaryId, CodeVersion, Key, Name, Row, Rows, Section, Version};
use colossal_door::{Answer, Code, Hash, Json, Path, view};

use super::pages::Budget;
use super::places::{missing, view_program};
use super::questions::own_boundary;
use super::visitor::{Named, Result, Visitor, read};
use super::{Next, Reaction};

/// The latest that someone sees. The current one is always among them.
const VERSIONS: usize = 100;

struct Search {
    boundary: BoundaryId,
    path: Path,
    name: Name,
    /// The first version that nobody has looked at.
    from: CodeVersion,
    found: VecDeque<view::Version>,
}

/// A program of this boundary itself, with its versions.
pub(crate) fn program(
    rows: &dyn Rows,
    visitor: &Visitor,
    inside: &Named,
    name: Name,
) -> Result<Reaction> {
    let search = Search {
        boundary: own_boundary(inside)?,
        path: inside.path.clone(),
        name,
        from: CodeVersion(0),
        found: VecDeque::new(),
    };
    search.go_on(rows, visitor)
}

impl Search {
    fn go_on(mut self, rows: &dyn Rows, visitor: &Visitor) -> Result<Reaction> {
        let section = |section| Key::Boundary(self.boundary, section);
        let Some(Row::Program(program)) =
            rows.get(&section(Section::Program(self.name.clone())))?
        else {
            return Err(missing(Code::NoProgram, "program", &self.path, &self.name).into());
        };
        let current = program.current;
        let first = section(Section::Version(self.from));
        let end = section(Section::Text(CodeVersion(0)));
        let mut budget = Budget::new();
        for row in rows.scan(&first..&end) {
            let (key, row) = row?;
            let (Key::Boundary(_, Section::Version(code)), Row::Version(version)) = (key, row)
            else {
                continue;
            };
            if budget.is_spent() {
                self.from = code;
                let next: Next = Box::new(|rows, visitor| self.go_on(rows, visitor));
                return Ok(Reaction::GoOn(visitor.signature(), next));
            }
            budget.spend(0);
            if version.program == self.name {
                self.found.push_back(view_version(code, &version));
            }
            if self.found.len() > VERSIONS {
                self.found.pop_front();
            }
        }
        if !self.found.iter().any(|it| it.version == current.0) {
            let version: Version = read(rows, &section(Section::Version(current)))?;
            self.found.push_front(view_version(current, &version));
        }
        Ok(Reaction::Answer(Answer::Found(Json::of(&view::Versions {
            program: view_program(self.name.0, program),
            versions: self.found.into(),
        }))))
    }
}

fn view_version(code: CodeVersion, version: &Version) -> view::Version {
    view::Version {
        version: code.0,
        sha256: Hash(version.text),
        goes: version.goes.map(|goes| goes.0),
    }
}
