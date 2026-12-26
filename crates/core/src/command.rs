//! What people and programs outside want done. All of it comes as one kind of record, so that it is
//! heard once and its right is checked in one place.

use serde::{Deserialize, Serialize};

use crate::boundary::Limits;
use crate::call::Evidence;
use crate::ids::{
    AgentRef, Attempt, BoundaryId, CallName, Caller, CodeVersion, Digest, Name, RequestId,
    TurnNumber,
};
use crate::names::HashKey;
use crate::record::NewAgent;
use crate::tool::Tool;
use crate::walls::{Door, Lock};

/// Lets a caller ask again until it has an answer, and be heard once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Request {
    pub caller: Caller,
    pub id: RequestId,
    /// Of all that was asked for, so that one id can't stand for two requests.
    pub digest: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Command {
    /// Makes the outermost boundary. Only the first record can.
    Begin {
        key: HashKey,
        limits: Limits,
    },
    /// The boundary's id follows from the record: [`BoundaryId::made_by`].
    MakeBoundary {
        parent: BoundaryId,
        /// No other in `parent` has it.
        name: Name,
        limits: Limits,
    },
    Boundary {
        id: BoundaryId,
        change: BoundaryChange,
    },

    /// The record's number becomes the program's version.
    AddProgram {
        boundary: BoundaryId,
        /// The hash of the machine's start that was made of its text.
        start: Digest,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
    },
    /// Only one that no agent runs.
    RemoveProgram {
        boundary: BoundaryId,
        code: CodeVersion,
    },

    /// Adds a tool, or puts it in the place of the one with this name.
    PutTool {
        boundary: BoundaryId,
        name: Name,
        tool: Tool,
    },
    RemoveTool {
        boundary: BoundaryId,
        name: Name,
    },

    MakeAgent {
        boundary: BoundaryId,
        new: NewAgent,
    },
    Agent {
        agent: AgentRef,
        change: AgentChange,
    },
    /// A message to the agent that people gave this name in a boundary.
    Message {
        boundary: BoundaryId,
        name: Name,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
        /// If there is no such agent, one is made that runs this.
        otherwise_make: Option<CodeVersion>,
    },
    /// A person's answer to an agent's question.
    Answer {
        question: CallName,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
    },
    /// What a person found out about a call of which nobody knows whether it happened.
    Settle {
        attempt: Attempt,
        evidence: Evidence,
    },
}

/// What those around a boundary may do with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BoundaryChange {
    /// Limits below what is used up refuse whatever is new and take nothing back.
    Limit(Limits),
    /// Nothing inside takes a step or makes a call until it is resumed. What went out comes back, and
    /// messages still arrive.
    Pause,
    Resume,
    /// Ends everything inside and deletes it.
    Delete,
    Lock {
        door: Door,
        lock: Lock,
    },
}

/// What someone outside may do with an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentChange {
    /// The code that its next turn runs.
    Upgrade(CodeVersion),
    /// Its helpers end with it.
    End,
    /// It takes no steps until someone resumes it.
    Hold,
    Resume,
    /// Ends the turn that is open, or puts aside the event that would begin it.
    EndTurn(TurnNumber),
}
