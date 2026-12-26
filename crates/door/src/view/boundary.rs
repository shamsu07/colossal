//! Boundaries, and what they hold but for agents: programs, tools, doors and people.

use colossal_core::{Address, Budget, Millis, Money, Name, Period, Right, Sending, Time};
use serde::{Deserialize, Serialize};

use crate::name::Part;
use crate::units::{Dollars, Limits};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Boundary {
    /// The outermost has none.
    pub name: String,
    #[serde(rename = "in", default, skip_serializing_if = "String::is_empty")]
    pub place: String,
    pub state: BoundaryState,
    pub privacy: Privacy,
    /// Living agents, at all depths.
    pub agents: u64,
    pub bytes: u64,
    pub spent: Spent,
    pub limits: Limits,
}

/// What was spent this day, this month and in all, and what is set aside for calls that aren't settled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spent {
    pub day: Dollars,
    pub month: Dollars,
    pub all: Dollars,
    pub set_aside: Dollars,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryState {
    Running,
    /// Nothing inside takes a step. One around it may be paused too.
    Paused,
    /// It is being deleted.
    Ending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Privacy {
    /// Those above may do inside what they may do in their own.
    Shared,
    /// Nobody above sees what is inside.
    Private,
    /// Those above may read it, once they have said that they look.
    Shown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Program {
    pub name: String,
    /// The one that turns begin with now.
    pub version: u64,
    /// How many living agents have it.
    pub agents: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Versions {
    #[serde(flatten)]
    pub program: Program,
    pub versions: Vec<Version>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub version: u64,
    /// When it goes, unless it becomes current again. The current one stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goes: Option<u64>,
}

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
    pub tools: std::collections::BTreeMap<String, Tool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub person: u64,
    pub name: String,
    pub rights: Vec<Right>,
}

/// The doors that are open in a boundary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Doors {
    pub open: Vec<Door>,
}

/// A door of a boundary. Those that it is for are directly inside.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "door", rename_all = "snake_case", deny_unknown_fields)]
pub enum Door {
    /// Between all that are inside.
    Among,
    /// From one to another, and not back.
    Between { from: Member, to: Member },
    /// Out of the boundary, for this one.
    Out { from: Member },
    /// Into the boundary, to this one.
    In {
        to: Member,
        /// Only from there. A path from the asker's own boundary.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
}

/// An agent with an `@` before its name, or a boundary, as in paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Member(pub Part);

fn once() -> Sending {
    Sending::Once
}

fn megabyte() -> u64 {
    1 << 20
}

fn hour() -> u64 {
    3_600
}

impl Spent {
    pub fn of(budget: &Budget, now: Time) -> Self {
        let [day, month, all] = budget.spending;
        let spent = |tally: colossal_core::Tally, period: Period| {
            Dollars::from(tally.of(period.number(now)).spent)
        };
        Self {
            day: spent(day, Period::Day),
            month: spent(month, Period::Month),
            all: spent(all, Period::All),
            set_aside: Money::into(all.held),
        }
    }
}

impl From<Member> for String {
    fn from(member: Member) -> Self {
        member.0.to_string()
    }
}

impl TryFrom<String> for Member {
    type Error = crate::name::BadName;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse().map(Self)
    }
}

impl From<Tool> for colossal_core::Tool {
    fn from(tool: Tool) -> Self {
        Self {
            address: tool.address,
            key: tool.key.map(|key| colossal_core::ToolKey {
                name: Name(key.name),
                header: Name(key.header),
            }),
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
        }
    }
}

impl From<colossal_core::Tool> for Tool {
    fn from(tool: colossal_core::Tool) -> Self {
        Self {
            address: tool.address,
            key: tool.key.map(|key| ToolKey {
                name: key.name.0,
                header: key.header.0,
            }),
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
        }
    }
}
