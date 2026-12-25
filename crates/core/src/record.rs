//! What the log says: everything that ever changes the state.

use serde::{Deserialize, Serialize};

use crate::agent::Given;
use crate::boundary::Limits;
use crate::call::{Evidence, Terms};
use crate::event::length;
use crate::ids::{
    AgentId, AgentRef, Attempt, BoundaryId, CallName, Caller, CodeVersion, Digest, GatewayId,
    Micros, Name, RecordNumber, RequestId, StepNumber, Time, TurnNumber,
};

/// A record with its place in the log.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    pub number: RecordNumber,
    /// The leader's clock. If it is behind the last record's time, that one counts.
    pub time: Time,
    pub record: Record,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Record {
    MakeBoundary {
        id: BoundaryId,
        /// None for the outermost.
        parent: Option<BoundaryId>,
        limits: Limits,
    },
    /// Limits below what is used up refuse whatever is new and take nothing back.
    SetLimits {
        id: BoundaryId,
        limits: Limits,
    },

    MakeAgent {
        request: Request,
        new: NewAgent,
    },
    Message {
        request: Request,
        to: AgentId,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
    },
    /// The code that the agent's next turn runs.
    Upgrade {
        agent: AgentRef,
        code: CodeVersion,
    },
    /// The agent's helpers end with it.
    End {
        agent: AgentRef,
    },

    Step(Step),
    Hold {
        agent: AgentRef,
        cause: HoldCause,
    },
    Resume {
        agent: AgentRef,
    },
    /// Ends the turn that is open, or puts aside the event that would begin it.
    EndTurn {
        agent: AgentRef,
        turn: TurnNumber,
    },

    /// `gateway` is going to send this attempt of a `once` call now.
    Claim {
        attempt: Attempt,
        gateway: GatewayId,
    },
    Settle {
        attempt: Attempt,
        evidence: Evidence,
    },
    /// A person's answer to an agent's question.
    Answer {
        question: CallName,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
    },
    /// Does what is due. If more is due than one record may do, the rest stays due.
    Tick,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NewAgent {
    /// Must be free.
    pub id: AgentId,
    pub boundary: BoundaryId,
    pub code: CodeVersion,
    /// Its first message.
    #[serde(with = "serde_bytes")]
    pub text: Vec<u8>,
}

/// Lets a caller ask again until it has an answer, and be heard once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Request {
    pub caller: Caller,
    pub id: RequestId,
    /// Of all that was asked for, so that one id can't stand for two requests.
    pub digest: Digest,
}

/// What came of running a step.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Step {
    pub agent: AgentRef,
    pub turn: TurnNumber,
    pub step: StepNumber,
    pub given: Given,
    /// How many events it was given, from the first.
    pub events: u32,
    pub ran: Micros,
    pub digest: Digest,
    pub result: StepResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StepResult {
    /// The turn goes on when something it waits for ends.
    Open(Vec<Effect>),
    /// The turn's writes count from now on. What it still waits for goes on, and comes to a later
    /// turn.
    Done(Vec<Effect>),
    /// The code threw this error.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HoldCause {
    ByPerson,
    /// The step ended its worker, and a second one when it ran alone.
    Crashed {
        turn: TurnNumber,
        step: StepNumber,
    },
    /// Running the open turn again before this step gave something else.
    Diverged {
        turn: TurnNumber,
        step: StepNumber,
    },
}

/// What code asks for. Every wait is under a tag. If several have the same one, it means the newest.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Effect {
    Set {
        name: Name,
        #[serde(with = "serde_bytes")]
        value: Vec<u8>,
    },
    Delete {
        name: Name,
    },
    Append {
        list: Name,
        #[serde(with = "serde_bytes")]
        item: Vec<u8>,
    },
    /// Cuts so many items off the front of a list, or all if it has fewer.
    Cut {
        list: Name,
        items: u64,
    },

    Call {
        tag: Name,
        deadline: Time,
        #[serde(with = "serde_bytes")]
        request: Vec<u8>,
        terms: Terms,
    },
    /// A question to a person, whose answer may have `room` bytes.
    Ask {
        tag: Name,
        deadline: Time,
        #[serde(with = "serde_bytes")]
        question: Vec<u8>,
        room: u64,
    },
    Timer {
        tag: Name,
        at: Time,
    },
    /// Waits for the agent's next message inside this turn.
    Receive {
        tag: Name,
        deadline: Time,
    },
    /// Stops waiting. If the end of the wait was saved before, it still comes.
    Cancel {
        tag: Name,
    },

    Send {
        to: AgentId,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
    },
    /// Makes an agent that ends with this one. Its boundary is this one's or inside it.
    Make(NewAgent),
    /// Ends a helper, or the agent itself.
    End {
        id: AgentId,
    },
}

impl Effect {
    pub(crate) fn bytes(&self) -> u64 {
        match self {
            Self::Set { value: text, .. }
            | Self::Append { item: text, .. }
            | Self::Call { request: text, .. }
            | Self::Ask { question: text, .. }
            | Self::Send { text, .. }
            | Self::Make(NewAgent { text, .. }) => length(text),
            Self::Delete { .. }
            | Self::Cut { .. }
            | Self::Timer { .. }
            | Self::Receive { .. }
            | Self::Cancel { .. }
            | Self::End { .. } => 0,
        }
    }

    /// The name or tag it is about.
    pub(crate) fn name(&self) -> Option<&Name> {
        match self {
            Self::Set { name, .. }
            | Self::Delete { name }
            | Self::Append { list: name, .. }
            | Self::Cut { list: name, .. }
            | Self::Call { tag: name, .. }
            | Self::Ask { tag: name, .. }
            | Self::Timer { tag: name, .. }
            | Self::Receive { tag: name, .. }
            | Self::Cancel { tag: name } => Some(name),
            Self::Send { .. } | Self::Make(_) | Self::End { .. } => None,
        }
    }
}
