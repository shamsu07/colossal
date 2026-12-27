//! Which tools a boundary has: its own, and those that it was handed from around it.
//!
//! A tool is handed only to the next boundary inside, and each use goes back the whole way to it. So
//! what is taken away anywhere is gone from everything below at once.

use std::collections::BTreeSet;
use std::io;

use serde::{Deserialize, Serialize};

use crate::address::{Address, RequestAddress};
use crate::boundary::Privacy;
use crate::ids::{AgentRef, BoundaryId, Name, RecordNumber};
use crate::key::{Key, Section};
use crate::rows::{Rows, damaged, read};
use crate::state;
use crate::tool::{NoCall, Tool, ToolKey};
use crate::tree;
use crate::walls::Lock;

/// A tool in the boundary whose key it uses.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OwnTool {
    pub tool: Tool,
    /// Where the person is at home who put it there. That boundary and those around it have to allow
    /// this.
    pub from: BoundaryId,
}

/// A tool that a boundary was handed.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Handed {
    /// What the people inside agreed to. They have to if their boundary is private.
    pub accepted: Option<Line>,
}

/// Who can listen when a tool is used. If it changes, a private boundary keeps to the line that it
/// accepted until it accepts the new one.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Line {
    /// The boundary whose key it is.
    pub owner: BoundaryId,
    pub address: Address,
    pub key: Option<ToolKey>,
}

/// A tool as those in a boundary have it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Found {
    pub name: Name,
    /// The boundary whose key it is.
    pub owner: BoundaryId,
    pub tool: Tool,
}

impl Line {
    fn of(found: Found) -> Self {
        Self {
            owner: found.owner,
            address: found.tool.address,
            key: found.tool.key,
        }
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.address.bytes() + self.key.as_ref().map_or(0, ToolKey::bytes)
    }
}

/// The tool that `agent` has for a request to this address. If it has several, the name that the
/// request has in place of a key decides.
pub fn find_tool(
    rows: &dyn Rows,
    agent: AgentRef,
    address: &str,
    name: Option<&Name>,
) -> io::Result<Result<Found, NoCall>> {
    let boundary = state::agent(rows, agent)?.boundary;
    let Some(name) = name else {
        return Ok(only_tool(&toolbox(rows, boundary)?, address));
    };
    let address: RequestAddress = match address.parse() {
        Ok(address) => address,
        Err(bad) => return Ok(Err(NoCall::BadAddress(bad))),
    };
    let found = named_tool(rows, boundary, name)?;
    Ok(found.and_then(|found| {
        if found.tool.address.covers(&address) {
            Ok(found)
        } else {
            Err(NoCall::OtherAddress)
        }
    }))
}

/// The one of these tools that is for this address.
pub(crate) fn only_tool(tools: &[Found], address: &str) -> Result<Found, NoCall> {
    let address: RequestAddress = address.parse().map_err(NoCall::BadAddress)?;
    let mut fitting = tools
        .iter()
        .filter(|found| found.tool.address.covers(&address));
    match (fitting.next(), fitting.next()) {
        (None, _) => Err(NoCall::NoTool),
        (Some(found), None) => Ok(found.clone()),
        (Some(_), Some(_)) => Err(NoCall::SeveralTools),
    }
}

/// All tools that those in a boundary can use.
pub(crate) fn toolbox(rows: &dyn Rows, boundary: BoundaryId) -> io::Result<Vec<Found>> {
    let names: BTreeSet<Name> = tool_names(rows, boundary).collect::<io::Result<_>>()?;
    let mut found = Vec::new();
    for name in names {
        found.extend(named_tool(rows, boundary, &name)?.ok());
    }
    Ok(found)
}

/// The names of a boundary's own tools and of those that it was handed. One that is both is its own,
/// and is there twice.
pub(crate) fn tool_names(
    rows: &dyn Rows,
    boundary: BoundaryId,
) -> impl Iterator<Item = io::Result<Name>> {
    let first = Key::Boundary(boundary, Section::Tool(Name::default()));
    let end = Key::Boundary(boundary, Section::Person(RecordNumber(0)));
    rows.scan(&first..&end).map(|row| match row?.0 {
        Key::Boundary(_, Section::Tool(name) | Section::Handed(name)) => Ok(name),
        other => Err(damaged(&format!("{other:?} among the tools"))),
    })
}

/// What a boundary would get if it accepted a tool that it was handed.
pub fn offered_tool(
    rows: &dyn Rows,
    boundary: BoundaryId,
    name: &Name,
) -> io::Result<Result<Line, NoCall>> {
    let handed: Option<Handed> = read(rows, &handed(boundary, name))?;
    match tree::boundary(rows, boundary)?.parent {
        Some(around) if handed.is_some() => Ok(named_tool(rows, around, name)?.map(Line::of)),
        _ => Ok(Err(NoCall::UnknownTool)),
    }
}

/// The tool that those in a boundary have under this name, wherever it is for.
pub fn named_tool(
    rows: &dyn Rows,
    boundary: BoundaryId,
    name: &Name,
) -> io::Result<Result<Found, NoCall>> {
    let mut lines = Vec::new();
    let mut next = Some(boundary);
    while let Some(owner) = next {
        if let Some(own) = read(rows, &own(owner, name))? {
            return use_tool(rows, name, owner, own, lines);
        }
        let Some(handed) = read::<Handed>(rows, &handed(owner, name))? else {
            break;
        };
        let around = tree::boundary(rows, owner)?;
        if around.privacy != Privacy::Shared {
            match handed.accepted {
                Some(line) => lines.push(line),
                None => return Ok(Err(NoCall::NotAccepted)),
            }
        }
        next = around.parent;
    }
    Ok(Err(NoCall::UnknownTool))
}

/// `lines` are what the private boundaries on the way accepted, the innermost first.
fn use_tool(
    rows: &dyn Rows,
    name: &Name,
    owner: BoundaryId,
    OwnTool { mut tool, from }: OwnTool,
    lines: Vec<Line>,
) -> io::Result<Result<Found, NoCall>> {
    if !allows_tools(rows, from)? {
        return Ok(Err(NoCall::NotAllowed));
    }
    if lines.iter().any(|line| line.owner != owner) {
        return Ok(Err(NoCall::NotAccepted));
    }
    if let Some(line) = lines.into_iter().next() {
        tool.address = line.address;
        tool.key = line.key;
    }
    Ok(Ok(Found {
        name: name.clone(),
        owner,
        tool,
    }))
}

/// Whether people who are at home in this boundary may bring tools of their own. Those in the outermost
/// always may.
pub(crate) fn allows_tools(rows: &dyn Rows, home: BoundaryId) -> io::Result<bool> {
    let around = state::boundaries(rows, home)?;
    let mut inner = around.iter().filter(|(_, it)| it.parent.is_some());
    Ok(inner.all(|(_, boundary)| boundary.own_tools == Lock::Open))
}

pub(crate) fn own(boundary: BoundaryId, name: &Name) -> Key {
    Key::Boundary(boundary, Section::Tool(name.clone()))
}

pub(crate) fn handed(boundary: BoundaryId, name: &Name) -> Key {
    Key::Boundary(boundary, Section::Handed(name.clone()))
}

pub(crate) fn tool_key(boundary: BoundaryId, name: &Name) -> Key {
    Key::Boundary(boundary, Section::ToolKey(name.clone()))
}

/// A key that a tool of this boundary [names](ToolKey), as it was sealed.
pub fn sealed_key(
    rows: &dyn Rows,
    boundary: BoundaryId,
    name: &Name,
) -> io::Result<Option<Vec<u8>>> {
    read(rows, &tool_key(boundary, name))
}
