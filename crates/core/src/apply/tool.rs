//! Adding, changing and removing tools.

use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::event::length;
use crate::ids::{BoundaryId, Name, Place};
use crate::key::{Key, Section};
use crate::limits;
use crate::rows::{ROW, Rows, read};
use crate::tool::{Tool, tools};

impl Changes<'_> {
    /// Adds a tool, or puts it in the place of the one with this name.
    pub(super) fn put_tool(&mut self, boundary: BoundaryId, name: Name, tool: Tool) -> Result<()> {
        self.boundary(boundary)?;
        if !is_plain(&name, &tool) {
            return Err(Refusal::BadTool.into());
        }
        let more = ROW + length(name.0.as_bytes()) + tool.bytes();
        if let Some(level) = self.crowded(Place::Boundary(boundary), more)? {
            return Err(Refusal::NoRoom(level).into());
        }
        let key = Key::Boundary(boundary, Section::Tool(name));
        let is_new = read::<Tool>(self, &key)?.is_none();
        if is_new && tools(self, boundary).count() >= limits::TOOLS {
            return Err(Refusal::TooManyTools.into());
        }
        Ok(self.write(key, tool)?)
    }

    pub(super) fn remove_tool(&mut self, boundary: BoundaryId, name: Name) -> Result<()> {
        let key = Key::Boundary(boundary, Section::Tool(name));
        if read::<Tool>(self, &key)?.is_none() {
            return Err(Refusal::NoTool.into());
        }
        Ok(self.delete(&key)?)
    }
}

/// Whether a gateway can do with it what it says.
fn is_plain(name: &Name, tool: &Tool) -> bool {
    let is_name = |name: &Name| (1..=limits::NAME).contains(&name.0.len());
    let is_header = |name: &Name| {
        is_name(name)
            && name
                .0
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    };
    let has_key = tool
        .key
        .as_ref()
        .is_none_or(|key| is_name(&key.name) && is_header(&key.header));
    is_name(name) && has_key && tool.room <= limits::ANSWER
}
