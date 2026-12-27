//! What people see: the JSON of answers, each a type with one definition.
//!
//! Times are in milliseconds since 1970, UTC. What isn't there is left out. Texts of agents that
//! aren't UTF-8 have `�` for what can't be shown.

use colossal_core::{Breach, Reason, Right};
use serde::{Deserialize, Serialize};

use crate::name::{Path, RequestName};
use crate::problem::Problem;

mod agent;
mod boundary;
mod cluster;
mod tool;

pub use agent::{
    Agent, AgentState, AgentValue, CallStage, Detail, List, Lists, On, Refused, Turn, TurnState,
    Value, Values, Wait, Why,
};
pub use boundary::{
    Boundary, BoundaryState, Door, Doors, Member, Offered, Person, Privacy, Program, Spent,
    Version, Versions,
};
pub use cluster::{Cluster, Health, Machine, Metrics, Role};
pub use tool::{Handed, Line, Price, Tool, ToolKey, Tools};

/// Some of many, and where the next ones begin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// For `?after=`. Without it these are the last ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// A request, by the id under which only its caller finds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    #[serde(flatten)]
    pub state: RequestState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RequestState {
    /// It was no message, and was carried out.
    Done,
    /// The turn that takes the message in isn't over.
    Waiting,
    Answered {
        reply: String,
    },
    Failed(Failed),
    /// Nobody will answer: a person ended the turn, or the agent ended.
    PutAside,
    /// The agent was deleted, and its answer with it.
    Deleted,
}

/// Why a turn failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    pub why: FailedWhy,
    /// The error that the code threw, or a sentence.
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedWhy {
    /// The code threw an error.
    Threw,
    /// It broke a rule or a limit of the kernel.
    Broke,
    /// A person ended the turn.
    Ended,
    /// The version that it ran is gone.
    Outdated,
    /// It came to something else on the engine of a new release.
    OtherEngine,
}

/// A change that was accepted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Done {
    pub id: String,
    /// The place of the change in the log.
    pub record: u64,
}

/// A change that would be accepted now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tried {
    pub id: String,
    pub dry_run: bool,
}

/// Someone who was added.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Added {
    pub id: String,
    /// For `/v1/people`.
    pub person: u64,
    /// Shown once. If the person drew their own secret, it goes at the end of this.
    pub key: String,
}

/// Who has the key that was used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Me {
    pub name: String,
    pub person: u64,
    /// The boundary in which they are at home, by its own name. The outermost has none.
    pub home: String,
    pub rights: Vec<Right>,
}

/// Some items of a list, in their order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Items {
    /// The place of the first of these, counted from the first that the list still has.
    pub from: u64,
    pub items: Vec<String>,
    /// How many the list has.
    pub length: u64,
}

/// Something that goes on only when a person does something.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stuck {
    #[serde(rename = "in", default, skip_serializing_if = "String::is_empty")]
    pub place: String,
    pub agent: String,
    #[serde(flatten)]
    pub needs: Needs,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "needs", rename_all = "snake_case")]
pub enum Needs {
    /// It is held, and takes no steps until it is resumed.
    Resume { held: colossal_core::Held },
    /// It asks this.
    Answer {
        question: String,
        text: String,
        until: u64,
    },
    /// A person has to agree before this goes out.
    Decide {
        call: String,
        tool: String,
        /// `None` if it is no request that a gateway would send.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        method: Option<String>,
        address: String,
        headers: Vec<(String, String)>,
        body: String,
        /// The most that it can cost.
        most: crate::units::Dollars,
        /// If nobody has agreed by then, the code goes on without it.
        until: u64,
        /// Of all this. Whoever agrees names it.
        request: crate::units::Hash,
    },
    /// Nobody knows whether this call happened.
    Settle {
        call: String,
        tool: String,
        address: String,
        /// The most that it can have cost.
        most: crate::units::Dollars,
        since: u64,
    },
}

#[derive(Serialize)]
struct Envelope<'a> {
    error: Error<'a>,
}

#[derive(Serialize)]
struct Error<'a> {
    code: &'a str,
    message: &'a str,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    place: Option<String>,
}

impl Request {
    pub fn new(name: RequestName, state: RequestState) -> Self {
        Self {
            id: name.to_string(),
            state,
        }
    }
}

impl From<Reason> for Failed {
    fn from(reason: Reason) -> Self {
        let broke = |breach: Breach| (FailedWhy::Broke, breach.to_string());
        let (why, reason) = match reason {
            Reason::Threw(error) => (FailedWhy::Threw, error),
            Reason::Broke(breach) => broke(breach),
            Reason::Ended => (FailedWhy::Ended, "a person ended the turn".to_owned()),
            Reason::Outdated => {
                let reason = "the version of the program that the turn ran is gone";
                (FailedWhy::Outdated, reason.to_owned())
            }
            Reason::OtherEngine => {
                let reason = "the turn came to something else on the engine that runs it now";
                (FailedWhy::OtherEngine, reason.to_owned())
            }
        };
        Self { why, reason }
    }
}

impl Problem {
    pub fn to_json(&self) -> Vec<u8> {
        let place = self.place.as_ref().filter(|place| !place.is_home());
        json(&Envelope {
            error: Error {
                code: self.code.word(),
                message: &self.message,
                place: place.map(Path::to_string),
            },
        })
    }
}

pub(crate) fn json(view: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(view).expect("views have only texts as keys")
}

/// Bytes as they are, for people.
pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// What an agent said or keeps, which is JSON, for people: a string without its quotes, and anything
/// else as it is written. It is the other way around with what people say to an agent.
pub fn said(json: &[u8]) -> String {
    serde_json::from_slice(json).unwrap_or_else(|_| text(json))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::problem::Code;

    #[test]
    fn people_see_what_an_agent_said_without_the_quotes() {
        for (json, right) in [
            (r#""It left on \"Monday\".""#, r#"It left on "Monday"."#),
            (r#"{"table": 4}"#, r#"{"table": 4}"#),
            ("42", "42"),
            ("", ""),
        ] {
            assert_eq!(said(json.as_bytes()), right);
        }
    }

    #[test]
    fn a_request_says_its_state_beside_its_id() {
        let failed = Failed::from(Reason::Threw("TypeError: x".to_owned()));
        for (state, right) in [
            (
                RequestState::Waiting,
                json!({"id": "7", "state": "waiting"}),
            ),
            (
                RequestState::Answered {
                    reply: "hi".to_owned(),
                },
                json!({"id": "7", "state": "answered", "reply": "hi"}),
            ),
            (
                RequestState::Failed(failed),
                json!({"id": "7", "state": "failed", "why": "threw", "reason": "TypeError: x"}),
            ),
        ] {
            let request = Request {
                id: "7".to_owned(),
                state,
            };
            let json = serde_json::to_value(&request).unwrap();
            assert_eq!(json, right);
            assert_eq!(serde_json::from_value::<Request>(json).unwrap(), request);
        }
    }

    #[test]
    fn a_problem_is_an_error_with_a_word_and_a_sentence() {
        let mut problem = Problem::new(Code::NoAgent, "no such agent: anna");
        let value = |problem: &Problem| -> serde_json::Value {
            serde_json::from_slice(&problem.to_json()).unwrap()
        };
        let error = json!({"code": "no_agent", "message": "no such agent: anna"});
        assert_eq!(value(&problem), json!({"error": error}));
        problem.place = Some("support/eu".parse().unwrap());
        assert_eq!(value(&problem)["error"]["in"], "support/eu");
    }
}
