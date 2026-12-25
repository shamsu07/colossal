//! Tools: where calls may go, with whose key, and on what terms.

use std::io;

use serde::{Deserialize, Serialize};

use crate::address::{Address, BadAddress, RequestAddress};
use crate::call::{Sending, Terms};
use crate::event::length;
use crate::ids::{AgentRef, BoundaryId, Millis, Money, Name, Time};
use crate::key::{Key, Section};
use crate::rows::{Rows, read, walk};
use crate::state;

/// An entry in a boundary, under a name.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Tool {
    /// Its requests go there or below.
    pub address: Address,
    /// None sends them as they are.
    pub key: Option<ToolKey>,
    /// The most often that a call may go out.
    pub sending: Sending,
    pub price: Price,
    /// The longest answer, in bytes.
    pub room: u64,
    /// The longest that a call may take, with all its attempts.
    pub patience: Millis,
}

/// Names a key of the boundary that has the tool, which no code ever sees.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolKey {
    pub name: Name,
    pub header: Name,
}

/// What an attempt costs.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Price {
    Fixed(Money),
    /// By a price list, which only the runtime reads, and never more than `worst`.
    List {
        name: Name,
        worst: Money,
    },
}

/// What a call asks for below what its tool allows. None takes all of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Less {
    pub sending: Option<Sending>,
    /// The worst case of this request by the tool's price list.
    pub worst: Option<Money>,
    pub room: Option<u64>,
    pub deadline: Option<Time>,
}

/// Why a call doesn't go out, in words for the author of the code that made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum NoCall {
    #[error(transparent)]
    BadAddress(BadAddress),
    #[error("the agent has no tool for this address")]
    NoTool,
    #[error("the agent has several tools for this address, and the request names none")]
    SeveralTools,
    #[error("the agent has no tool with this name")]
    UnknownTool,
    #[error("the tool with this name is for another address")]
    OtherAddress,
    #[error("the call asks for more than its tool allows: {0}")]
    TooMuch(Term),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum Term {
    #[error("to go out more often")]
    Sending,
    #[error("to cost more")]
    Money,
    #[error("a longer answer")]
    Room,
    #[error("more time")]
    Time,
}

/// A tool as an agent has it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Found {
    pub name: Name,
    /// The boundary whose key it is.
    pub owner: BoundaryId,
    pub tool: Tool,
}

/// The tool that `agent` has for a request to this address. If it has several, the name that the
/// request has in place of a key decides.
pub fn find_tool(
    rows: &dyn Rows,
    agent: AgentRef,
    address: &str,
    name: Option<&Name>,
) -> io::Result<Result<Found, NoCall>> {
    let address: RequestAddress = match address.parse() {
        Ok(address) => address,
        Err(bad) => return Ok(Err(NoCall::BadAddress(bad))),
    };
    let owner = state::agent(rows, agent)?.boundary;
    if let Some(name) = name {
        let tool: Option<Tool> = read(rows, &Key::Boundary(owner, Section::Tool(name.clone())))?;
        return Ok(match tool {
            None => Err(NoCall::UnknownTool),
            Some(tool) if !tool.address.covers(&address) => Err(NoCall::OtherAddress),
            Some(tool) => Ok(Found {
                name: name.clone(),
                owner,
                tool,
            }),
        });
    }
    let mut found = Err(NoCall::NoTool);
    for tool in tools(rows, owner) {
        let (name, tool) = tool?;
        if !tool.address.covers(&address) {
            continue;
        }
        if found.is_ok() {
            return Ok(Err(NoCall::SeveralTools));
        }
        found = Ok(Found { name, owner, tool });
    }
    Ok(found)
}

/// The tools of a boundary itself.
pub(crate) fn tools(
    rows: &dyn Rows,
    boundary: BoundaryId,
) -> impl Iterator<Item = io::Result<(Name, Tool)>> {
    let keys = boundary.rows_from(Section::Tool(Name::default()));
    walk(rows, &keys.start..&keys.end, |key| {
        if let Key::Boundary(_, Section::Tool(name)) = key {
            Some(name)
        } else {
            None
        }
    })
}

impl Tool {
    pub(crate) fn bytes(&self) -> u64 {
        let mut texts = vec![self.address.to_string()];
        if let Price::List { name, .. } = &self.price {
            texts.push(name.0.clone());
        }
        if let Some(key) = &self.key {
            texts.extend([key.name.0.clone(), key.header.0.clone()]);
        }
        texts.iter().map(|text| length(text.as_bytes())).sum()
    }

    fn worst(&self) -> Money {
        match self.price {
            Price::Fixed(price) => price,
            Price::List { worst, .. } => worst,
        }
    }

    /// The terms and the deadline of a call that is made now.
    pub fn terms(&self, less: &Less, now: Time) -> Result<(Terms, Time), NoCall> {
        let latest = now.after(self.patience);
        let deadline = less.deadline.unwrap_or(latest);
        if deadline > latest {
            return Err(NoCall::TooMuch(Term::Time));
        }
        let terms = Terms {
            sending: less.sending.unwrap_or(self.sending),
            worst: less.worst.unwrap_or(self.worst()),
            room: less.room.unwrap_or(self.room),
        };
        self.check(terms)?;
        let worst = match self.price {
            Price::Fixed(price) if terms.worst < price => {
                return Err(NoCall::TooMuch(Term::Money));
            }
            Price::Fixed(price) => price,
            Price::List { .. } => terms.worst,
        };
        Ok((Terms { worst, ..terms }, deadline))
    }

    /// Whether a call may still go out on these terms.
    pub(crate) fn check(&self, terms: Terms) -> Result<(), NoCall> {
        if terms.sending > self.sending {
            return Err(NoCall::TooMuch(Term::Sending));
        }
        if terms.worst > self.worst() {
            return Err(NoCall::TooMuch(Term::Money));
        }
        if terms.room > self.room {
            return Err(NoCall::TooMuch(Term::Room));
        }
        Ok(())
    }
}
