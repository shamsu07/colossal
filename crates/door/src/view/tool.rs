//! Tools: a boundary's own, and those that it was handed from around it.

use std::collections::BTreeMap;

use colossal_core::{Address, BoundaryId, Millis, Name, Sending};
use serde::{Deserialize, Serialize};

use crate::units::Dollars;

/// As people put it and see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub address: Address,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<ToolKey>,
    /// How often a call may go out.
    #[serde(default = "once")]
    pub sending: Sending,
    pub price: Price,
    /// The longest answer.
    #[serde(default = "megabyte")]
    pub answer_bytes: u64,
    /// The longest that a call may take, with all its attempts.
    #[serde(default = "hour")]
    pub seconds: u64,
    /// Whether a person has to agree to each request before it goes out.
    #[serde(default)]
    pub ask_first: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolKey {
    /// That of a key in the same boundary, put with `/v1/tool-keys`.
    pub name: String,
    pub header: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Price {
    /// The same for each attempt.
    Each(Dollars),
    /// By a price list, and never more than `most`.
    List { name: String, most: Dollars },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tools {
    /// The boundary's own.
    pub tools: BTreeMap<String, Tool>,
    /// One with the name of an own tool isn't used.
    pub handed: BTreeMap<String, Handed>,
}

/// A tool that a boundary was handed, as it is there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handed {
    /// None if it can't be used now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<Tool>,
    /// Why it can't be used, in a sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_not: Option<String>,
    /// What the people of a private boundary would agree to, if they didn't yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offered: Option<Line>,
}

/// Who can listen when a tool is used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// The number of the boundary whose tool it is, as it is in the keys of its people.
    pub owner: u64,
    pub address: Address,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<ToolKey>,
}

fn once() -> Sending {
    Sending::Once
}

fn megabyte() -> u64 {
    1 << 20
}

fn hour() -> u64 {
    3_600
}

impl From<Tool> for colossal_core::Tool {
    fn from(tool: Tool) -> Self {
        Self {
            address: tool.address,
            key: tool.key.map(ToolKey::into),
            sending: tool.sending,
            price: match tool.price {
                Price::Each(price) => colossal_core::Price::Fixed(price.into()),
                Price::List { name, most } => colossal_core::Price::List {
                    name: Name(name),
                    worst: most.into(),
                },
            },
            room: tool.answer_bytes,
            patience: Millis(tool.seconds.saturating_mul(1_000)),
            ask_first: tool.ask_first,
        }
    }
}

impl From<colossal_core::Tool> for Tool {
    fn from(tool: colossal_core::Tool) -> Self {
        Self {
            address: tool.address,
            key: tool.key.map(ToolKey::from),
            sending: tool.sending,
            price: match tool.price {
                colossal_core::Price::Fixed(price) => Price::Each(price.into()),
                colossal_core::Price::List { name, worst } => Price::List {
                    name: name.0,
                    most: worst.into(),
                },
            },
            answer_bytes: tool.room,
            seconds: tool.patience.0 / 1_000,
            ask_first: tool.ask_first,
        }
    }
}

impl From<Line> for colossal_core::Line {
    fn from(line: Line) -> Self {
        Self {
            owner: BoundaryId(line.owner),
            address: line.address,
            key: line.key.map(ToolKey::into),
        }
    }
}

impl From<colossal_core::Line> for Line {
    fn from(line: colossal_core::Line) -> Self {
        Self {
            owner: line.owner.0,
            address: line.address,
            key: line.key.map(ToolKey::from),
        }
    }
}

impl From<ToolKey> for colossal_core::ToolKey {
    fn from(key: ToolKey) -> Self {
        Self {
            name: Name(key.name),
            header: Name(key.header),
        }
    }
}

impl From<colossal_core::ToolKey> for ToolKey {
    fn from(key: colossal_core::ToolKey) -> Self {
        Self {
            name: key.name.0,
            header: key.header.0,
        }
    }
}
