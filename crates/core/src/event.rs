//! What reaches an agent: messages, and the ends of what it waited for.

use serde::{Deserialize, Serialize};

use crate::boundary::Short;
use crate::ids::{AgentId, AgentRef, Caller, EffectId, Name, TurnNumber};

/// What a step works on.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Event {
    Message(Message),
    /// The end of a wait. Each wait has exactly one, unless the code cancelled it.
    Resolved {
        wait: EffectId,
        tag: Name,
        outcome: Outcome,
    },
    /// A message came back, because nobody lives at its address any more.
    Returned {
        to: AgentId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Message {
    pub from: Sender,
    pub body: Body,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Sender {
    Outside(Caller),
    Agent(AgentRef),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Body {
    Text(#[serde(with = "serde_bytes")] Vec<u8>),
    /// Word from the kernel that this turn of a helper failed.
    HelperFailed(TurnNumber),
}

/// How a wait ended.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Outcome {
    /// The provider's or the person's answer, whatever it says.
    Answered(#[serde(with = "serde_bytes")] Vec<u8>),
    /// There was an answer, but longer than the call allowed.
    TooLarge,
    /// The call did not happen.
    Failed,
    /// The call did not go out, or not again, because this level has too little money left.
    NoMoney(Short),
    /// The deadline passed first.
    TimedOut,
    /// The deadline passed, and nobody knows whether the call happened.
    Unknown,
    /// The timer's time has come.
    Fired,
    /// The next message, for code that asked for it inside its turn.
    Received(Message),
}

/// An event that waits for its step.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Queued {
    /// How many messages in a row led to this event, each set off by the one before.
    pub chain: u16,
    pub event: Event,
}

/// What one sender takes up of an inbox.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Share {
    pub messages: u32,
    pub bytes: u64,
}

/// A message without room at its receiver, which waits with its sender.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Outgoing {
    /// The turn that sent it.
    pub turn: TurnNumber,
    pub chain: u16,
    pub body: Body,
}

impl Event {
    pub(crate) fn bytes(&self) -> u64 {
        match self {
            Self::Message(message) => message.body.bytes(),
            Self::Resolved { tag, outcome, .. } => length(tag.0.as_bytes()) + outcome.bytes(),
            Self::Returned { .. } => 0,
        }
    }
}

impl Body {
    /// Word from the kernel is never refused for its size, so it has none.
    pub(crate) fn bytes(&self) -> u64 {
        match self {
            Self::Text(text) => length(text),
            Self::HelperFailed(_) => 0,
        }
    }
}

impl Outcome {
    fn bytes(&self) -> u64 {
        match self {
            Self::Answered(answer) => length(answer),
            Self::Received(message) => message.body.bytes(),
            Self::TooLarge
            | Self::Failed
            | Self::NoMoney(_)
            | Self::TimedOut
            | Self::Unknown
            | Self::Fired => 0,
        }
    }
}

pub(crate) fn length(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).expect("a length fits 64 bits")
}
