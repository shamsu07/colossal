//! What people and programs outside want done. All of it comes as one kind of record, so that it is
//! heard once and its right is checked in one place.

use crate::tool::Tool;
use serde::{Deserialize, Serialize};

use crate::boundary::Limits;
use crate::call::Evidence;
use crate::ids::{
    AgentId, AgentRef, Attempt, BoundaryId, CallName, Caller, CodeVersion, Digest, Name, RequestId,
    TurnNumber,
};
use crate::record::NewAgent;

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

    MakeAgent(NewAgent),
    Agent {
        agent: AgentRef,
        change: AgentChange,
    },
    Message {
        to: AgentId,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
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
