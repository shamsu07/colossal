//! What comes back.

use colossal_core::{Attempt, Caller, Name};
use serde::{Deserialize, Serialize};

use crate::problem::Problem;
use crate::view;

/// Everyone who asks gets one. More follows an [`Answer::Open`] if that was asked for: what is
/// [`Live`], and at last another answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    Found(Json),
    /// The message is saved and nobody has answered it yet, or the agent is watched.
    Open(Json),
    /// This person was added. Only the door knows the key, if it drew that.
    Added(Caller),
    /// Text that isn't JSON.
    Text(String),
    Problem(Problem),
}

/// A [view](crate::view), written once and passed on as it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Json(#[serde(with = "serde_bytes")] pub Vec<u8>);

/// What someone hears who watches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Live {
    /// A part of the body of a provider's answer.
    Piece {
        attempt: Attempt,
        tool: Name,
        speech: Speech,
        /// The place of its first byte in the body.
        at: u64,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    /// How the agent stands now: a [`view::Detail`].
    Agent(Json),
}

/// How a provider writes what a model says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Speech {
    /// Anthropic's Messages.
    Messages,
    /// `OpenAI`'s Chat Completions, which many others speak as well.
    ChatCompletions,
    /// `OpenAI`'s Responses.
    Responses,
    /// In a way that nobody here knows.
    Other,
}

impl Json {
    pub fn of(view: &impl Serialize) -> Self {
        Self(view::json(view))
    }
}

impl From<Problem> for Answer {
    fn from(problem: Problem) -> Self {
        Self::Problem(problem)
    }
}
