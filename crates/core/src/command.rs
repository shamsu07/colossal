//! What people and programs outside want done. All of it comes as one kind of record, so that it is
//! heard once and its right is checked in one place.

use serde::{Deserialize, Serialize};

use crate::budget::Limits;
use crate::call::{Decision, Evidence};
use crate::ids::{
    AgentRef, Attempt, BoundaryId, CallName, Caller, CodeVersion, Digest, Name, RecordNumber,
    RequestId, TurnNumber,
};
use crate::names::HashKey;
use crate::people::Person;
use crate::program::Build;
use crate::record::{NewAgent, Setup};
use crate::tool::Tool;
use crate::toolbox::Line;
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
    /// Makes the outermost boundary, once.
    Begin {
        hash_key: HashKey,
        limits: Limits,
        /// Those of [`Caller::FIRST`], who has every right.
        name: Name,
        key: Digest,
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

    /// Makes a program, or gives it a new version. That is current from now on, for all its agents.
    /// The record's number becomes the version. If the current one has the same text, nothing changes.
    PutProgram {
        boundary: BoundaryId,
        name: Name,
        /// What was made of its text.
        build: Build,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
    },
    /// Makes a version of the program that is still there current again.
    UseVersion {
        boundary: BoundaryId,
        name: Name,
        code: CodeVersion,
    },
    /// Takes the current version of a program from around a private boundary into it, where it is a
    /// program of its own from then on.
    TakeProgram {
        boundary: BoundaryId,
        name: Name,
        code: CodeVersion,
    },
    /// Only one that no agent has.
    RemoveProgram {
        boundary: BoundaryId,
        name: Name,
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

    /// Together with the boundary, the record's number becomes the [`Caller`].
    AddPerson {
        boundary: BoundaryId,
        person: Person,
    },
    /// Takes someone's key back.
    RemovePerson {
        person: Caller,
    },
    /// Says that the caller looks into a boundary that is shown to them, before they do.
    Look {
        boundary: BoundaryId,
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
        /// If there is no such agent, one like this is made.
        otherwise_make: Option<Setup>,
    },
    /// A person's answer to an agent's question.
    Answer {
        question: CallName,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
    },
    /// Whether a call may go out whose tool asks first.
    Decide(Decision),
    /// What a person found out about a call of which nobody knows whether it happened.
    Settle {
        attempt: Attempt,
        evidence: Evidence,
    },
}

/// Locks, accepting, showing, hiding and keys belong to those inside, the rest to those around.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    /// Hands it a tool of the boundary around it.
    Hand(Name),
    TakeBack(Name),
    /// Whether people who are at home in it may bring tools of their own.
    OwnTools(Lock),
    /// Agrees to a tool that a private boundary was handed, as it is now.
    Accept {
        tool: Name,
        line: Line,
    },
    /// Puts these two people in charge, who are at home in it and have every right. It becomes
    /// private.
    Entrust([RecordNumber; 2]),
    /// Lets those above read what is inside, once they said that they [look](Command::Look).
    Show,
    Hide,
    /// Adds a key for its tools, or puts it in the place of the one with this name. Calls have it from
    /// the next time they go out.
    PutToolKey {
        name: Name,
        /// Only those who run the kernel can open it.
        #[serde(with = "serde_bytes")]
        sealed: Vec<u8>,
    },
    RemoveToolKey(Name),
}

/// What someone outside may do with an agent.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentChange {
    /// Gives it another program, from its next turn on.
    Program(Name),
    Limit(Limits),
    /// Its helpers end with it.
    End,
    /// It takes no steps until someone resumes it.
    Hold,
    Resume,
    /// Ends the turn that is open, or puts aside the event that would begin it.
    EndTurn(TurnNumber),
}
