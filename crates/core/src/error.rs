//! Why a record or a step was not accepted.

use std::io;

use serde::{Deserialize, Serialize};

use crate::ids::{Place, RecordNumber};
use crate::people::Right;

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
    #[error("a name has 1 to 256 bytes")]
    BadName,
    #[error("the boundary has another with this name")]
    BoundaryExists,
    #[error("the door is for something that isn't directly inside")]
    NotInside,
    #[error("the boundary belongs to an agent")]
    MadeByAgent,

    #[error("no such person, or the key was taken back")]
    NoPerson,
    #[error("no right for this: {0:?}")]
    NoRight(Right),
    #[error("the boundary is private")]
    Private,
    #[error("nobody can take back their own key")]
    OwnKey,
    #[error("agents inside run a program from around the boundary")]
    RunsOthersPrograms,
    #[error("two people with every right in the boundary have to be in charge")]
    NotInCharge,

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

    #[error("no such program")]
    NoProgram,
    #[error("an agent has the program")]
    ProgramInUse,
    #[error("the program has no such version, or none any more")]
    NoVersion,

    #[error("no such tool")]
    NoTool,
    #[error("the tool's name or header can't be one, or its answers are too long")]
    BadTool,
    #[error("the boundary has 100 tools")]
    TooManyTools,
    #[error("the tool isn't what was agreed to any more")]
    OtherTool,
    /// Those around the boundary where they are at home don't allow it.
    #[error("no tools of one's own here")]
    NoOwnTools,
    #[error("no such key")]
    NoToolKey,
    #[error("the key's name can't be one, or the key is empty or longer than 4 KB")]
    BadToolKey,
    #[error("the boundary has 100 keys")]
    TooManyToolKeys,

    #[error("no such agent")]
    NoAgent,
    #[error("the agent exists")]
    AgentExists,
    /// The names have the same hash. Only another name helps.
    #[error("the name meets that of another agent, and can't be used")]
    NameMeets,
    #[error("boundary {0} has its number of agents")]
    TooManyAgents(Place),
    #[error("the message or program is too large")]
    TooLarge,
    #[error("no room at {0}")]
    NoRoom(Place),

    #[error("the agent is held")]
    Held,
    #[error("the agent isn't held")]
    NotHeld,
    /// It is about a turn or step that isn't the next one.
    #[error("the agent is past this step")]
    Stale,
    /// It ran before the time that a limit on steps gave it.
    #[error("the step is too early")]
    NotYet,
    #[error("the step had other events than those that come next")]
    WrongEvents,

    #[error("nobody waits for this answer")]
    NoWait,
    /// It was settled, or is not the call's last attempt.
    #[error("no such attempt")]
    NoAttempt,
    #[error("the call or boundary is in no state for this")]
    WrongState,
    #[error("the call sends another request than the one that was agreed to")]
    OtherRequest,
}

/// The rule that a step broke. Its turn fails, and the code's maker can read why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum Breach {
    #[error("over 1,000 effects or 8 MB of them in a step")]
    TooManyEffects,
    #[error("a name of no or over 256 bytes")]
    BadName,
    #[error("a value, item or message over 1 MB")]
    TooLarge,
    #[error("an answer of over 8 MB asked for")]
    AnswerTooLarge,
    #[error("over 1,000 open calls, timers and questions")]
    TooManyWaits,
    #[error("over 1,000 live helpers and boundaries")]
    TooManyInside,
    #[error("no room at {0}")]
    NoRoom(Place),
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
    #[error("the agent has another helper with this name")]
    HelperExists,
    #[error("the agent made no boundary with this name")]
    NoBoundary,
    #[error("the door is for something that isn't directly inside")]
    NotInside,
    #[error("the agent made another boundary with this name")]
    BoundaryExists,
    #[error("boundaries and agents nest too deep")]
    TooDeep,
    #[error("no such tool")]
    NoTool,
    #[error("the boundary has 100 tools")]
    TooManyTools,
    #[error("no such program in the helper's boundary or around it")]
    NoProgram,
    #[error("boundary {0} has its number of agents")]
    TooManyAgents(Place),
}
