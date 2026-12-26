//! What is remembered of a request from outside, and what its caller can learn.

use std::io;

use serde::{Deserialize, Serialize};

use crate::agent::{Failure, Reason};
use crate::ids::{AgentRef, Caller, Digest, RecordNumber, RequestId, TurnNumber};
use crate::key::{Key, Part};
use crate::rows::{Rows, read};

/// The proof that a request was accepted. It is kept until the request's id is too old to be used
/// again, and for as long after the request was settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Receipt {
    pub record: RecordNumber,
    pub digest: Digest,
    pub fate: Fate,
}

/// What became of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Fate {
    /// It was carried out, and there is nothing more to say.
    Done,
    /// It is a message, and the turn that takes it in isn't over.
    Waiting,
    /// This turn took the message in, and has a [`Part::Reply`].
    Answered(AgentRef, TurnNumber),
    /// This turn took the message in, and has a [`Part::Failure`].
    Failed(AgentRef, TurnNumber),
    /// Nobody will answer the message: a person ended the turn, or the agent ended.
    PutAside,
}

/// [`Fate`], as the caller hears it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Reply {
    Done,
    Waiting,
    Answered(Vec<u8>),
    Failed(Reason),
    PutAside,
    /// The agent was deleted, and its answer with it.
    Deleted,
}

/// The record that accepted a request, and what came of it. None if it was refused, never came or is
/// forgotten.
pub fn reply(
    rows: &dyn Rows,
    caller: Caller,
    request: RequestId,
) -> io::Result<Option<(RecordNumber, Reply)>> {
    let receipt: Option<Receipt> = read(rows, &Key::Request(caller, request))?;
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    let reply = match receipt.fate {
        Fate::Done => Reply::Done,
        Fate::Waiting => Reply::Waiting,
        Fate::Answered(agent, turn) => {
            let text = read(rows, &Key::Agent(agent, Part::Reply(turn)))?;
            text.map_or(Reply::Deleted, Reply::Answered)
        }
        Fate::Failed(agent, turn) => {
            let failure = read(rows, &Key::Agent(agent, Part::Failure(turn)))?;
            failure.map_or(Reply::Deleted, |failure: Failure| {
                Reply::Failed(failure.reason)
            })
        }
        Fate::PutAside => Reply::PutAside,
    };
    Ok(Some((receipt.record, reply)))
}
