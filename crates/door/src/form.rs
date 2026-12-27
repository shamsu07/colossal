//! What people send: the JSON of requests that change something. A field that isn't here is an error,
//! so that a typing mistake never changes nothing in silence.

use colossal_core::Right;
use serde::{Deserialize, Serialize};

use crate::units::{Dollars, Hash, Limits};
use crate::view::Said;

/// `POST /v1/agents/NAME/messages`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub text: Said,
    /// If there is no such agent, one is made that runs this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// Those of an agent that is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Limits>,
}

/// `POST /v1/agents`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAgent {
    pub name: String,
    pub program: String,
    /// Its first message.
    pub text: Said,
    #[serde(default)]
    pub limits: Limits,
}

/// `PUT /v1/agents/NAME/program`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub program: String,
}

/// `POST /v1/agents/NAME/end-turn`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    /// So that nobody ends another turn than the one they saw.
    pub turn: u64,
}

/// `PUT /v1/programs/NAME/current` and `POST /v1/programs/NAME/take`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub version: u64,
}

/// `PUT /v1/tool-keys/NAME`
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolKey {
    pub key: String,
}

/// `POST /v1/boundaries`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewBoundary {
    pub name: String,
    #[serde(default)]
    pub limits: Limits,
}

/// `POST /v1/boundary/hand` and `/take-back`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub tool: String,
}

/// `POST /v1/boundary/entrust`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct People {
    pub people: [u64; 2],
}

/// `POST /v1/people`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPerson {
    pub name: String,
    pub rights: Vec<Right>,
    /// The SHA-256 of a secret that the person drew, in hexadecimal. Without it the door draws one and
    /// shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_hash: Option<Hash>,
}

/// `POST /v1/questions/ID`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub text: Said,
}

/// `POST /v1/calls/ID/agree`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Yes {
    /// The hash of the request that the person saw, so that nobody agrees to another.
    pub request: Hash,
    /// The call may go out for so long from now on.
    #[serde(default = "hour")]
    pub seconds: u64,
}

/// `POST /v1/calls/ID/refuse`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct No {
    pub request: Hash,
}

/// `POST /v1/calls/ID`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub happened: bool,
    /// What the code gets as the body of the answer, if it happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// What was charged.
    pub cost: Dollars,
}

fn hour() -> u64 {
    3_600
}

impl std::fmt::Debug for ToolKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ToolKey")
    }
}
