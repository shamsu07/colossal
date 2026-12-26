//! The events that a program takes and the outcomes that it returns, as `engine/README.md` describes
//! them.

use std::collections::BTreeMap;

use colossal_worker::{Tag, Wait};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What is left of the agent's limits.
#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct Left {
    /// In billionths of a dollar.
    pub(crate) money: u64,
    /// Microseconds of a processor that the turn may still run.
    pub(crate) time: u64,
}

#[derive(Debug, Serialize)]
pub(crate) struct Handed<'a> {
    pub(crate) left: Left,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) turn: Option<&'a Beginning>,
    #[serde(flatten)]
    pub(crate) event: &'a Event,
}

/// What comes with the first event of a turn.
#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct Beginning {
    pub(crate) number: u64,
    pub(crate) values: BTreeMap<String, Value>,
    pub(crate) lists: BTreeMap<String, usize>,
    pub(crate) complete: bool,
    /// What earlier turns still wait for. Here each turn is its agent's first.
    pub(crate) waits: [(); 0],
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Event {
    Message { from: Value, body: Value },
    Returned { to: String },
    Call(End),
    Ask(End),
    Receive(End),
    Timer(End),
}

/// How a wait ended.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct End {
    tag: Tag,
    #[serde(flatten)]
    answer: Answer,
}

#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum Answer {
    Came {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    },
    /// What a person or another agent said.
    Said {
        #[serde(skip_serializing_if = "Option::is_none")]
        from: Option<Value>,
        body: Value,
    },
    Lost {
        error: String,
        code: &'static str,
    },
    Rang {},
}

impl Event {
    pub(crate) fn end(wait: Wait, answer: Answer) -> Self {
        match wait {
            Wait::Call(tag) => Self::Call(End { tag, answer }),
            Wait::Ask(tag) => Self::Ask(End { tag, answer }),
            Wait::Receive(tag) => Self::Receive(End { tag, answer }),
            Wait::Timer(tag) => Self::Timer(End { tag, answer }),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Outcome {
    #[serde(flatten)]
    pub(crate) status: Status,
    pub(crate) effects: Vec<Effect>,
    pub(crate) shown: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub(crate) enum Status {
    Open,
    Done { result: Option<Value> },
    Failed { reason: String },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Effect {
    Call(Call),
    Ask {
        tag: Tag,
        question: Value,
        deadline: i64,
    },
    Receive {
        tag: Tag,
    },
    Timer {
        tag: Tag,
        at: i64,
    },
    Cancel(Wait),
    Send {
        to: String,
    },
    // The rig compares these as texts, and nothing in its world needs them.
    Make {},
    End {},
    Set {},
    Delete {},
    Append {},
    Cut {},
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Call {
    pub(crate) tag: Tag,
    pub(crate) method: String,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    #[serde(default)]
    pub(crate) body: String,
    /// In base64, if they are no text.
    pub(crate) bytes: Option<String>,
}
