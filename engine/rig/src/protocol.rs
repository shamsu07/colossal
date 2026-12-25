//! The events that a program takes and the outcomes that it returns, as `engine/README.md` describes
//! them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What is left of the agent's limits.
#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct Left {
    pub(crate) cents: u64,
}

#[derive(Debug, Serialize)]
pub(crate) struct Handed<'a> {
    pub(crate) left: Left,
    #[serde(flatten)]
    pub(crate) event: &'a Event,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Event {
    Message {
        body: Value,
        values: BTreeMap<String, Value>,
        lists: BTreeMap<String, usize>,
    },
    Answer {
        tag: u64,
        #[serde(flatten)]
        answer: Answer,
    },
    Timer {},
}

#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum Answer {
    Came {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    },
    Lost {
        error: String,
    },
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
    Cancel { tag: u64 },
    Timer { at: Option<i64> },
    // The rig compares these as texts, and nothing in its world needs them.
    Set {},
    Delete {},
    Append {},
    Cut {},
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Call {
    pub(crate) tag: u64,
    pub(crate) method: String,
    pub(crate) url: String,
    pub(crate) headers: Vec<(String, String)>,
    #[serde(default)]
    pub(crate) body: String,
}
