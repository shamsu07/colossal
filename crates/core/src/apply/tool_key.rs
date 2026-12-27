//! Adding and removing the keys of a boundary's tools. Nothing here can open one.

use std::io;

use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::event::length;
use crate::ids::{BoundaryId, Caller, Name, Place};
use crate::key::{Key, Section};
use crate::limits;
use crate::rows::{ROW, Rows};
use crate::toolbox::{allows_tools, tool_key};

impl Changes<'_> {
    /// Whoever may bring no tools may bring no key either. It would go to a tool that someone else put
    /// there, and show the calls to whoever has the account.
    pub(super) fn put_tool_key(
        &mut self,
        caller: Caller,
        boundary: BoundaryId,
        name: &Name,
        sealed: Vec<u8>,
    ) -> Result<()> {
        let bytes = length(&sealed);
        if !name.is_proper() || !(1..=limits::TOOL_KEY).contains(&bytes) {
            return Err(Refusal::BadToolKey.into());
        }
        if !allows_tools(self, caller.home)? {
            return Err(Refusal::NoOwnTools.into());
        }
        let key = tool_key(boundary, name);
        if self.get(&key)?.is_none() && self.count_tool_keys(boundary)? >= limits::TOOL_KEYS {
            return Err(Refusal::TooManyToolKeys.into());
        }
        let more = ROW + length(name.0.as_bytes()) + bytes;
        if let Some(level) = self.crowded(Place::Boundary(boundary), more)? {
            return Err(Refusal::NoRoom(level).into());
        }
        Ok(self.write(key, sealed)?)
    }

    pub(super) fn remove_tool_key(&mut self, boundary: BoundaryId, name: &Name) -> Result<()> {
        let key = tool_key(boundary, name);
        if self.get(&key)?.is_none() {
            return Err(Refusal::NoToolKey.into());
        }
        Ok(self.delete(&key)?)
    }

    fn count_tool_keys(&self, boundary: BoundaryId) -> io::Result<usize> {
        let keys = boundary.rows_from(Section::ToolKey(Name::default()));
        let rows = self.scan(&keys.start..&keys.end);
        let is_one = |key: &Key| matches!(key, Key::Boundary(_, Section::ToolKey(_)));
        rows.map(|row| Ok(usize::from(is_one(&row?.0)))).sum()
    }
}
