//! Agents, what they wait for, what they keep, and their turns.

use colossal_core::Held;
use serde::{Deserialize, Serialize};

use super::{Failed, Said, Spent};
use crate::units::Limits;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub name: String,
    /// Where it is, from the asker's own boundary, which is left out.
    #[serde(rename = "in", default, skip_serializing_if = "String::is_empty")]
    pub place: String,
    pub program: String,
    pub state: AgentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<Held>,
    /// The number of the last turn begun, 0 before the first.
    pub turn: u64,
    /// Messages that wait for the next turn.
    pub inbox: u32,
    /// Failed turns in a row.
    pub failed_turns: u8,
    /// Living agents that it made, and theirs.
    pub agents: u64,
    pub bytes: u64,
    pub spent: Spent,
    pub limits: Limits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// It has nothing to do.
    Idle,
    /// Its next step can run or runs.
    Running,
    /// A turn is open and waits for something.
    Waiting,
    /// It takes no steps until someone resumes it.
    Held,
    /// A boundary around it is paused or being deleted.
    Stopped,
    Ended,
}

/// One agent, with what it waits for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detail {
    #[serde(flatten)]
    pub agent: Agent,
    pub waits: Vec<Wait>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    /// What the code calls it.
    pub tag: String,
    /// The latest time at which the wait ends.
    pub until: u64,
    #[serde(flatten)]
    pub on: On,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "for", rename_all = "snake_case")]
pub enum On {
    Call {
        call: String,
        tool: String,
        address: String,
        stage: CallStage,
        /// How often it has gone out, or was about to.
        attempts: u32,
    },
    /// A person's answer.
    Answer {
        question: String,
        #[serde(deserialize_with = "Said::from_parts")]
        text: Said,
        /// Whether `text` is only the start of a long one, as a string.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cut: bool,
    },
    /// The agent's next message.
    Message,
    Timer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallStage {
    /// A person has to agree to it first.
    Asking,
    /// It is tried again later.
    Paused,
    /// It is about to go out.
    Ready,
    /// It may be at the provider.
    Sent,
    /// Nobody knows whether it happened.
    Unknown,
}

/// Why an agent does nothing, or does what it does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Why {
    /// In sentences, the most important first.
    pub because: Vec<String>,
    #[serde(flatten)]
    pub detail: Detail,
    /// What the open turn asked for and didn't get.
    pub refused: Vec<Refused>,
    /// The last turn that failed, if it is still kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failed: Option<Turn>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub tag: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub turn: u64,
    #[serde(flatten)]
    pub state: TurnState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TurnState {
    Open {
        /// Of the program.
        version: u64,
        steps: u32,
        /// The processor time of its steps, in microseconds.
        ran: u64,
    },
    Failed(Failed),
    Done {
        #[serde(deserialize_with = "Said::from_parts")]
        reply: Said,
    },
}

/// The name of a value, and its size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentValue {
    pub name: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Value {
    pub name: String,
    pub value: Said,
}

pub type Values = super::Page<AgentValue>;
pub type Lists = super::Page<List>;

/// The name of a list, and how many items it has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct List {
    pub name: String,
    pub length: u64,
}
