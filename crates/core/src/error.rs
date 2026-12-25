//! Why a record or a step was not accepted.

use std::io;

use serde::{Deserialize, Serialize};

use crate::ids::{BoundaryId, RecordNumber};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The record doesn't fit the state and changed nothing. Every replica refuses it alike.
    #[error(transparent)]
    Refused(#[from] Refusal),

    /// The rows can't be read or written, or contradict each other. The replica has to stop, and
    /// throw away what this record wrote.
    #[error("the state can't be used: {0}")]
    Rows(#[from] io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum Refusal {
    #[error("no such boundary")]
    NoBoundary,
    #[error("there is an outermost boundary")]
    HasBegun,
    /// Agents' ids begin with the client and customer of their boundary, which one inside keeps.
    #[error("the numbers of client and customer aren't those of the boundary")]
    WrongPrefix,
    #[error("the door is for something that isn't directly inside")]
    NotInside,
    /// A boundary around it is paused or being deleted.
    #[error("the agent's boundary is stopped")]
    Stopped,
    #[error("boundaries nest too deep")]
    TooDeep,

    /// It was accepted before, by this record.
    #[error("the request was accepted in record {}", .0.0)]
    Repeated(RecordNumber),
    #[error("the request's id was used for another request")]
    RequestReused,
    #[error("the request is over an hour old, or from the future")]
    RequestExpired,

    /// No program that agents in this boundary may run.
    #[error("no such program")]
    NoProgram,
    #[error("an agent runs the program")]
    ProgramInUse,

    #[error("no such tool")]
    NoTool,
    #[error("the tool's name or header can't be one, or its answers are too long")]
    BadTool,
    #[error("the boundary has 100 tools")]
    TooManyTools,

    #[error("no such agent")]
    NoAgent,
    #[error("the agent exists")]
    AgentExists,
    #[error("boundary {0} has its number of agents")]
    TooManyAgents(BoundaryId),
    #[error("the message or program is too large")]
    TooLarge,
    #[error("no room at {0}")]
    NoRoom(Level),

    #[error("the agent is held")]
    Held,
    #[error("the agent isn't held")]
    NotHeld,
    /// It is about a turn or step that isn't the next one.
    #[error("the agent is past this step")]
    Stale,
    #[error("the step had other events than those that come next")]
    WrongEvents,

    #[error("nobody waits for this answer")]
    NoWait,
    /// It was settled, or is not the call's last attempt.
    #[error("no such attempt")]
    NoAttempt,
    #[error("the call is in no state for this")]
    WrongState,
}

/// The rule that a step broke. Its turn fails, and the code's maker can read why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum Breach {
    #[error("over 1,000 effects or 8 MB of them in a step")]
    TooManyEffects,
    #[error("a name over 256 bytes")]
    NameTooLong,
    #[error("a value, item or message over 1 MB")]
    TooLarge,
    #[error("an answer of over 8 MB asked for")]
    AnswerTooLarge,
    #[error("over 1,000 open calls, timers and questions")]
    TooManyWaits,
    #[error("over 1,000 live helpers and boundaries")]
    TooManyInside,
    #[error("no room at {0}")]
    NoRoom(Level),
    #[error("already waiting for a message")]
    AlreadyReceiving,
    #[error("an open turn that waits for nothing")]
    NeverWakes,
    #[error("the turn takes too long to run again")]
    TurnTooLong,
    #[error("the steps of the turn hold over 48 MB")]
    TurnTooLarge,
    #[error("over 10,000 requests from outside in a turn")]
    TooManyRequests,
    #[error("the turn sets and appends over 16 MB")]
    WritesTooMuch,
    #[error("the turn replaces or deletes values of over 16 MB")]
    ReplacesTooMuch,
    #[error("over 1,000 messages in a chain")]
    ChainTooLong,
    #[error("the helper's id is taken")]
    AgentExists,
    #[error("the helper's id is of another client, customer or family")]
    OtherFamily,
    #[error("the agent made no boundary with this name")]
    NoBoundary,
    #[error("the door is for something that isn't directly inside")]
    NotInside,
    #[error("the agent made another boundary with this name")]
    BoundaryExists,
    #[error("boundaries and agents nest too deep")]
    TooDeep,
    #[error("no such program in the helper's boundary or around it")]
    NoProgram,
    #[error("boundary {0} has its number of agents")]
    TooManyAgents(BoundaryId),
    #[error("not a helper of this agent")]
    NotAHelper,
}

/// Whose limit it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Level {
    Agent,
    Boundary(BoundaryId),
}

impl std::fmt::Display for Level {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Agent => formatter.write_str("the agent"),
            Self::Boundary(boundary) => write!(formatter, "boundary {boundary}"),
        }
    }
}
