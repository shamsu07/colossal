//! What can be asked: questions, which change nothing, and changes.
//!
//! Things have the names here that people gave them, and the node finds out what they stand for. It
//! trusts nothing in an [`Ask`], since it comes from a process that anyone out there may have taken
//! over.

use colossal_core::{
    AgentChange, BoundaryChange, CodeVersion, Digest, Limits, Lock, Money, Name, RecordNumber,
    Right, Setup, Tool,
};
use serde::{Deserialize, Serialize};

use crate::key::Signature;
use crate::name::{CallId, Part, Path, RequestName};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub signature: Signature,
    /// The boundary, or for some questions the agent, that it is about.
    pub place: Path,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum What {
    Question(Question),
    Change {
        /// Under it, the change is made once, however often it is asked for.
        id: RequestName,
        change: Change,
        how: How,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum How {
    /// Make it, and say no more than that.
    Make,
    /// Make it, and go on about the reply to the message that it is.
    Follow(Follow),
    /// Only say what would come of it.
    Try,
}

/// What someone wants to hear about a request until it is settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Follow {
    /// Only how it was settled.
    Reply,
    /// Also what models say meanwhile.
    Live,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Question {
    /// Whose key it is.
    Me,
    Request(RequestName, Option<Follow>),

    Agents(Page),
    Agent(Name),
    Why(Name),
    Turns(Name),
    /// What its models say, and how it stands whenever that changes, for as long as someone listens.
    Watch(Name),
    Values(Name, Page),
    Value {
        agent: Name,
        value: Name,
    },
    Lists(Name, Page),
    Items {
        agent: Name,
        list: Name,
        from: u64,
        limit: u32,
    },

    Programs(Page),
    Program(Name),
    Tools,
    Tool(Name),
    Boundaries(Page),
    Boundary,
    Doors,
    People(Page),
    /// Whatever goes on only when a person does something, at all depths.
    Stuck(Page),

    Cluster,
    Metrics,
}

/// The next items of a list, after the last one that someone has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    /// As it was in the page before.
    pub after: Option<String>,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Message {
        agent: Name,
        text: String,
        /// Such an agent is made if there is none.
        otherwise_make: Option<Setup>,
    },
    /// The same, but there may be none yet.
    MakeAgent {
        agent: Name,
        text: String,
        setup: Setup,
    },
    Agent(Name, AgentChange),

    PutProgram {
        name: Name,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
    },
    UseVersion(Name, CodeVersion),
    RemoveProgram(Name),

    PutTool(Name, Tool),
    RemoveTool(Name),
    PutToolKey(Name, ToolSecret),
    RemoveToolKey(Name),

    MakeBoundary(Name, Limits),
    Boundary(BoundaryChange),
    Door(Door, Lock),
    /// Says that someone looks into a boundary that is shown to them.
    Look,

    AddPerson {
        name: Name,
        rights: Vec<Right>,
        key: NewKey,
    },
    RemovePerson(RecordNumber),

    Answer {
        question: CallId,
        text: String,
    },
    Settle {
        call: CallId,
        finding: Finding,
    },
}

/// The hash of a new person's secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NewKey {
    /// The door drew the secret and shows it once.
    Drawn(Digest),
    /// The person drew it, and nobody else has seen it.
    Theirs(Digest),
}

/// The key of a tool. It can't be printed by accident.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSecret(pub String);

/// What a person found out about a call of which nobody knew whether it happened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Finding {
    /// It did, and this is what the code gets as the body of its answer.
    Happened {
        answer: String,
        cost: Money,
    },
    DidNotHappen {
        cost: Money,
    },
}

/// A [`Door`](colossal_core::Door) by names. The parts are directly inside the boundary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Door {
    Among,
    Between { from: Part, to: Part },
    Out(Part),
    In { to: Part, from: Option<Path> },
}

impl std::fmt::Debug for ToolSecret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ToolSecret")
    }
}

impl How {
    pub fn follow(self) -> Option<Follow> {
        match self {
            Self::Follow(follow) => Some(follow),
            Self::Make | Self::Try => None,
        }
    }
}
