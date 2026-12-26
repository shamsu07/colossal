//! Names of things, and the units they are counted in.

use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// An agent's address: client, customer and a hash of its name. Whoever has it has no right to
/// anything, and after the agent's end another may live there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AgentId(pub u128);

/// The number of a record in the log. Never used twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RecordNumber(pub u64);

/// One agent for as long as it lives. `birth` is the record that made it, so nothing meant for it
/// reaches a later agent at the same address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AgentRef {
    pub id: AgentId,
    pub birth: RecordNumber,
}

impl AgentRef {
    /// Not above any other.
    pub(crate) const FIRST: Self = Self {
        id: AgentId(0),
        birth: RecordNumber(0),
    };
}

/// A boundary for as long as it is there. Never used again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BoundaryId(pub u64);

impl BoundaryId {
    /// The one that all others are inside of.
    pub const OUTERMOST: Self = Self(0);

    /// The one that this record made, or the `place`th effect of its step.
    pub const fn made_by(record: RecordNumber, place: u16) -> Self {
        // A step has at most a thousand effects.
        Self(record.0 << 10 | place as u64)
    }
}

/// Whose rows, or whose rights.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Place {
    Boundary(BoundaryId),
    Agent(AgentRef),
}

impl Place {
    /// Not above any other.
    pub(crate) const FIRST: Self = Self::Boundary(BoundaryId::OUTERMOST);
}

/// Counts an agent's turns from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TurnNumber(pub u64);

impl TurnNumber {
    pub(crate) fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Counts a turn's steps from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct StepNumber(pub u32);

impl StepNumber {
    /// Not below any step.
    pub(crate) const LAST: Self = Self(u32::MAX);

    pub(crate) fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// What an agent asked for, by where it asked: the `place`th effect of that step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EffectId {
    pub turn: TurnNumber,
    pub step: StepNumber,
    pub place: u16,
}

impl EffectId {
    /// Not above any other.
    pub(crate) const FIRST: Self = Self::first_of(TurnNumber(0));

    /// Not above any other of this turn.
    pub(crate) const fn first_of(turn: TurnNumber) -> Self {
        Self {
            turn,
            step: StepNumber(0),
            place: 0,
        }
    }
}

/// A call's name for life, through every attempt. It is also the key against doubles that a
/// `keyed` tool gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CallName {
    pub agent: AgentRef,
    pub effect: EffectId,
}

/// One sending of a call. Numbers count from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Attempt {
    pub call: CallName,
    pub number: u32,
}

/// The version of an agent's code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CodeVersion(pub u64);

/// One start of a gateway process. A gateway that is started again is another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct GatewayId(pub u64);

/// A person or program outside, who has a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Caller {
    /// Where they are at home.
    pub home: BoundaryId,
    /// The record that added them.
    pub number: RecordNumber,
}

impl Caller {
    /// Who makes the outermost boundary. Not above any other.
    pub const FIRST: Self = Self {
        home: BoundaryId::OUTERMOST,
        number: RecordNumber(0),
    };
}

/// The caller's own name for a request. It says when it was made, so that one that is too old to be
/// remembered can be told from a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RequestId {
    pub made: Time,
    pub nonce: u64,
}

/// Milliseconds since 1970, UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Time(pub u64);

impl Time {
    #[must_use]
    pub fn after(self, pause: Millis) -> Self {
        Self(self.0.saturating_add(pause.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Millis(pub u64);

/// Processor time, in microseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Micros(pub u64);

/// Billionths of a dollar. As a limit, [`Money::MAX`] is none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Money(pub u64);

impl Money {
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self(u64::MAX);

    /// Sums stop at the largest amount, which is above every limit.
    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }

    #[must_use]
    pub fn less(self, other: Self) -> Self {
        Self(self.0.saturating_sub(other.0))
    }
}

/// Where a step's random numbers come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Seed(pub [u8; 32]);

/// A hash of something the caller wants to recognise again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Digest(pub [u8; 32]);

impl Digest {
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }
}

/// What code calls a value, a list or something it waits for.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Name(pub String);

impl From<&str> for Name {
    fn from(name: &str) -> Self {
        Self(name.to_owned())
    }
}

impl fmt::Display for AgentRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:032x} of record {}", self.id.0, self.birth.0)
    }
}

impl fmt::Display for Place {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Boundary(boundary) => write!(formatter, "boundary {boundary}"),
            Self::Agent(agent) => write!(formatter, "agent {agent}"),
        }
    }
}

impl fmt::Display for BoundaryId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
