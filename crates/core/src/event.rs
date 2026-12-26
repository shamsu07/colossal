//! What reaches an agent: messages, and the ends of what it waited for.

use serde::{Deserialize, Serialize};

use crate::budget::Short;
use crate::ids::{AgentId, AgentRef, Caller, EffectId, Name, RequestId, Time, TurnNumber};
use crate::tool::NoCall;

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
    /// A message came back, because there is nobody where it went.
    Returned {
        to: Recipient,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Message {
    pub from: Origin,
    pub body: Body,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Origin {
    /// Whoever asked finds the turn's reply under the request's id.
    Outside(Caller, RequestId),
    Agent(AgentRef),
    /// The receiver made it, and gave it this name.
    Helper(AgentRef, Name),
}

/// Whom an agent writes to, in its own words.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Recipient {
    Agent(AgentId),
    /// The one that it made with this name and hasn't ended.
    Helper(Name),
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

impl Origin {
    pub(crate) fn sender(&self) -> Sender {
        match self {
            Self::Outside(caller, _) => Sender::Outside(*caller),
            Self::Agent(agent) | Self::Helper(agent, _) => Sender::Agent(*agent),
        }
    }

    /// Of the name that comes with it.
    fn bytes(&self) -> u64 {
        match self {
            Self::Outside(..) | Self::Agent(_) => 0,
            Self::Helper(_, name) => length(name.0.as_bytes()),
        }
    }
}

impl Recipient {
    pub(crate) fn bytes(&self) -> u64 {
        match self {
            Self::Agent(_) => 0,
            Self::Helper(name) => length(name.0.as_bytes()),
        }
    }
}

/// How a wait ended.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Outcome {
    /// A person's words, or the provider's answer whatever it says: its status, headers and body, as
    /// the runtime encodes them.
    Answered(#[serde(with = "serde_bytes")] Vec<u8>),
    /// There was an answer, but longer than the call allowed.
    TooLarge,
    /// The call did not happen.
    Failed,
    /// The call did not go out, or not again, because this level has too little money left.
    NoMoney(Short),
    /// The call did not go out, or not again, because the agent may not make it.
    Refused(NoCall),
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
    pub sent: Time,
    pub chain: u16,
    /// What its sender called the receiver, in case it comes back.
    pub to: Recipient,
    pub body: Body,
}

impl Event {
    /// The request that brought it, if it is a message from outside.
    pub(crate) fn request(&self) -> Option<(Caller, RequestId)> {
        let (Self::Message(message)
        | Self::Resolved {
            outcome: Outcome::Received(message),
            ..
        }) = self
        else {
            return None;
        };
        match &message.from {
            Origin::Outside(caller, request) => Some((*caller, *request)),
            Origin::Agent(_) | Origin::Helper(..) => None,
        }
    }

    pub(crate) fn bytes(&self) -> u64 {
        match self {
            Self::Message(message) => message.bytes(),
            Self::Resolved { tag, outcome, .. } => length(tag.0.as_bytes()) + outcome.bytes(),
            Self::Returned { to } => to.bytes(),
        }
    }
}

impl Message {
    pub(crate) fn bytes(&self) -> u64 {
        self.from.bytes() + self.body.bytes()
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
            Self::Received(message) => message.bytes(),
            Self::TooLarge
            | Self::Failed
            | Self::NoMoney(_)
            | Self::Refused(_)
            | Self::TimedOut
            | Self::Unknown
            | Self::Fired => 0,
        }
    }
}

pub(crate) fn length(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).expect("a length fits 64 bits")
}
