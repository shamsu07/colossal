//! Boundaries, and what they hold but for agents and tools: programs, doors and people.

use colossal_core::{Budget, Money, Period, Right, Time};
use serde::{Deserialize, Serialize};

use crate::name::Part;
use crate::units::{Dollars, Hash, Limits};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Boundary {
    /// The outermost has none.
    pub name: String,
    #[serde(rename = "in", default, skip_serializing_if = "String::is_empty")]
    pub place: String,
    pub state: BoundaryState,
    /// Nothing inside goes on before someone resumes this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<Paused>,
    pub privacy: Privacy,
    /// Whether people who are at home in it may bring tools of their own.
    pub own_tools: bool,
    /// Living agents, at all depths.
    pub agents: u64,
    pub bytes: u64,
    pub spent: Spent,
    pub limits: Limits,
}

/// The outermost one that is paused, of a boundary and all around it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paused {
    /// `..` if it is around the one in which the asker is at home.
    #[serde(rename = "in", default, skip_serializing_if = "String::is_empty")]
    pub place: String,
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
    /// Nothing inside takes a step.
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

/// A program that a private boundary can take in from around it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offered {
    pub name: String,
    pub version: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub version: u64,
    /// The SHA-256 of its text.
    pub sha256: Hash,
    /// When it goes, unless it becomes current again. The current one stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goes: Option<u64>,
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
