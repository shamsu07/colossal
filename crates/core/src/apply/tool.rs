//! Adding and removing tools, and handing them to the boundaries inside.

use std::io;

use crate::agent::Deed;
use crate::boundary::Privacy;
use crate::changes::Changes;
use crate::error::{Breach, Error, Refusal, Result};
use crate::event::length;
use crate::ids::{AgentRef, BoundaryId, Caller, Name, Place};
use crate::limits;
use crate::rows::{ROW, Rows};
use crate::state;
use crate::tool::{NoCall, Tool};
use crate::toolbox::{
    Found, Handed, Line, OwnTool, allows_tools, handed, offered_tool, only_tool, own, tool_names,
    toolbox,
};
use crate::tree;

use super::step::Halt;

/// Why a boundary doesn't get a tool.
pub(super) enum NotHanded {
    NoTool,
    TooMany,
    NoRoom(Place),
}

impl Changes<'_> {
    /// Adds a tool, or puts it in the place of the one with this name.
    pub(super) fn put_tool(
        &mut self,
        caller: Caller,
        boundary: BoundaryId,
        name: &Name,
        tool: Tool,
    ) -> Result<()> {
        self.boundary(boundary)?;
        if !is_plain(name, &tool) {
            return Err(Refusal::BadTool.into());
        }
        let from = caller.home;
        if !allows_tools(self, from)? {
            return Err(Refusal::NoOwnTools.into());
        }
        let key = own(boundary, name);
        if self.get(&key)?.is_none() {
            self.check_count(boundary)??;
        }
        self.check_room(boundary, name, tool.bytes())??;
        Ok(self.write(key, OwnTool { tool, from })?)
    }

    pub(super) fn remove_tool(&mut self, boundary: BoundaryId, name: &Name) -> Result<()> {
        let key = own(boundary, name);
        if self.get(&key)?.is_none() {
            return Err(Refusal::NoTool.into());
        }
        Ok(self.delete(&key)?)
    }

    /// Hands a tool of the boundary around it to this one, for as long as it is there.
    pub(super) fn hand(
        &mut self,
        to: BoundaryId,
        name: &Name,
    ) -> io::Result<Result<(), NotHanded>> {
        let has_tool = match tree::boundary(self, to)?.parent {
            Some(around) => {
                self.get(&own(around, name))?.is_some()
                    || self.get(&handed(around, name))?.is_some()
            }
            None => false,
        };
        if !has_tool {
            return Ok(Err(NotHanded::NoTool));
        }
        let key = handed(to, name);
        if self.get(&key)?.is_some() {
            return Ok(Ok(()));
        }
        if let Err(full) = self.check_count(to)? {
            return Ok(Err(full));
        }
        if let Err(full) = self.check_room(to, name, 0)? {
            return Ok(Err(full));
        }
        self.write(key, Handed { accepted: None })?;
        Ok(Ok(()))
    }

    pub(super) fn take_back(
        &mut self,
        from: BoundaryId,
        name: &Name,
    ) -> io::Result<Result<(), NotHanded>> {
        let key = handed(from, name);
        if self.get(&key)?.is_none() {
            return Ok(Err(NotHanded::NoTool));
        }
        self.delete(&key)?;
        Ok(Ok(()))
    }

    /// An agent hands one of its tools to a boundary that it made.
    pub(super) fn hand_own(
        &mut self,
        agent: AgentRef,
        to: &Name,
        tool: &Name,
    ) -> Result<Deed, Halt> {
        let boundary = self.own_boundary(agent, to)?;
        self.hand(boundary, tool)??;
        Ok(Deed::Handed { boundary })
    }

    pub(super) fn take_back_own(
        &mut self,
        agent: AgentRef,
        from: &Name,
        tool: &Name,
    ) -> Result<Deed, Halt> {
        let boundary = self.own_boundary(agent, from)?;
        self.take_back(boundary, tool)??;
        Ok(Deed::TookBack { boundary })
    }

    /// Those inside a private boundary agree to a tool, and to nothing that it may have become since
    /// they looked.
    pub(super) fn accept(&mut self, id: BoundaryId, name: &Name, line: Line) -> Result<()> {
        if tree::boundary(self, id)?.privacy == Privacy::Shared {
            return Err(Refusal::WrongState.into());
        }
        let key = handed(id, name);
        if self.get(&key)?.is_none() {
            return Err(Refusal::NoTool.into());
        }
        if offered_tool(self, id, name)?.as_ref() != Ok(&line) {
            return Err(Refusal::OtherTool.into());
        }
        self.check_room(id, name, line.bytes())??;
        let accepted = Some(line);
        Ok(self.write(key, Handed { accepted })?)
    }

    fn check_count(&self, boundary: BoundaryId) -> io::Result<Result<(), NotHanded>> {
        let names: Vec<Name> = tool_names(self, boundary).collect::<io::Result<_>>()?;
        Ok(if names.len() < limits::TOOLS {
            Ok(())
        } else {
            Err(NotHanded::TooMany)
        })
    }

    fn check_room(
        &mut self,
        boundary: BoundaryId,
        name: &Name,
        bytes: u64,
    ) -> io::Result<Result<(), NotHanded>> {
        let more = ROW + length(name.0.as_bytes()) + bytes;
        let full = self.crowded(Place::Boundary(boundary), more)?;
        Ok(full.map_or(Ok(()), |level| Err(NotHanded::NoRoom(level))))
    }

    /// The tool for a call that names none. A step may make many such calls, so it goes through the
    /// agent's tools once.
    pub(super) fn only_tool(
        &mut self,
        agent: AgentRef,
        address: &str,
    ) -> io::Result<Result<Found, NoCall>> {
        let boundary = state::agent(self, agent)?.boundary;
        let tools = match self.tools.take() {
            Some((of, tools)) if of == boundary => tools,
            Some(_) | None => toolbox(self, boundary)?,
        };
        let found = only_tool(&tools, address);
        self.tools = Some((boundary, tools));
        Ok(found)
    }
}

impl From<NotHanded> for Refusal {
    fn from(why: NotHanded) -> Self {
        match why {
            NotHanded::NoTool => Self::NoTool,
            NotHanded::TooMany => Self::TooManyTools,
            NotHanded::NoRoom(level) => Self::NoRoom(level),
        }
    }
}

impl From<NotHanded> for Error {
    fn from(why: NotHanded) -> Self {
        Self::Refused(why.into())
    }
}

impl From<NotHanded> for Halt {
    fn from(why: NotHanded) -> Self {
        let breach = match why {
            NotHanded::NoTool => Breach::NoTool,
            NotHanded::TooMany => Breach::TooManyTools,
            NotHanded::NoRoom(level) => Breach::NoRoom(level),
        };
        breach.into()
    }
}

/// Whether a gateway can do with it what it says.
fn is_plain(name: &Name, tool: &Tool) -> bool {
    let is_header = |name: &Name| {
        let mut bytes = name.0.bytes();
        name.is_proper()
            && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    };
    let has_key = tool
        .key
        .as_ref()
        .is_none_or(|key| key.name.is_proper() && is_header(&key.header));
    name.is_proper() && has_key && tool.room <= limits::ANSWER
}
