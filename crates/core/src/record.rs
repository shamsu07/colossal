//! What the log says: everything that ever changes the state.

use serde::{Deserialize, Serialize};

use crate::agent::Given;
use crate::budget::Limits;
use crate::call::Evidence;
use crate::command::{Command, Request};
use crate::event::{Recipient, length};
use crate::ids::{
    AgentRef, Attempt, BoundaryId, CodeVersion, Digest, GatewayId, Micros, Name, RecordNumber,
    StepNumber, Time, TurnNumber,
};
use crate::limits;
use crate::program::Build;
use crate::tool::Less;
use crate::walls::Lock;

/// A record with its place in the log.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    pub number: RecordNumber,
    /// The leader's clock. If it is behind the last record's time, that one counts.
    pub time: Time,
    pub record: Record,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Record {
    /// What someone outside wants done.
    Outside {
        request: Request,
        command: Command,
    },

    Step(Step),
    /// The agent can't get past this step, which comes next.
    Stuck {
        agent: AgentRef,
        turn: TurnNumber,
        step: StepNumber,
        cause: StuckCause,
    },

    /// `gateway` is going to send this attempt of a `once` call now.
    Claim {
        attempt: Attempt,
        gateway: GatewayId,
    },
    Settle {
        attempt: Attempt,
        evidence: Evidence,
    },
    /// Does what is due. If more is due than one record may do, the rest stays due.
    Tick,
    /// The leader's engine has made this version of a program anew. The steps that come after this
    /// began with that.
    Rebuild {
        boundary: BoundaryId,
        code: CodeVersion,
        build: Build,
    },
    /// The state is from a copy of a cluster that is gone. This is the first record of the new one, and
    /// comes in no other place. `name` and `key` are those of [`Caller::FIRST`](crate::Caller::FIRST)
    /// from now on.
    Restore {
        name: Name,
        key: Digest,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NewAgent {
    /// No other living agent has it from the same maker, or from outside in the same boundary.
    pub name: Name,
    pub setup: Setup,
    /// Its first message.
    #[serde(with = "serde_bytes")]
    pub text: Vec<u8>,
}

/// What a new agent is.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Setup {
    /// That of the nearest boundary that has one with this name.
    pub program: Name,
    /// For the agent and all that it makes.
    pub limits: Limits,
}

/// What came of running a step.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Step {
    pub agent: AgentRef,
    pub turn: TurnNumber,
    pub step: StepNumber,
    pub given: Given,
    /// How many events it was given, from the first.
    pub events: u32,
    pub ran: Micros,
    pub digest: Digest,
    pub result: StepResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StepResult {
    /// The turn goes on when something it waits for ends.
    Open(Vec<Effect>),
    /// The turn's writes count from now on. What it still waits for goes on, and comes to a later
    /// turn. The reply is for those outside whose messages the turn took in.
    Done {
        effects: Vec<Effect>,
        #[serde(with = "serde_bytes")]
        reply: Vec<u8>,
    },
    /// The code threw this error.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StuckCause {
    /// It ended its worker, and a second one when it ran alone.
    Crashed,
    /// Running the open turn again before it gave something else. If another engine has run it since,
    /// the turn ends, and what the step was for begins the next one.
    Diverged,
    /// The version that the open turn runs is gone. The turn ends, and what the step was for begins
    /// the next one.
    Outdated,
    /// The program ended two workers while it loaded.
    NotLoaded,
}

/// A request to one of the agent's tools. If it can't go out, the reason is its outcome.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NewCall {
    pub tag: Name,
    /// Which tool, if the code names one. Else the address decides.
    pub tool: Option<Name>,
    pub address: String,
    /// The method, headers and body, as the runtime encodes them.
    #[serde(with = "serde_bytes")]
    pub content: Vec<u8>,
    pub less: Less,
}

/// Where in itself an agent makes something.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Within {
    Itself,
    /// A boundary that it made, by the name it has for it.
    Boundary(Name),
}

/// A [`Door`], as an agent names it. It can't name anyone outside, so what may come in comes from
/// anywhere.
///
/// [`Door`]: crate::Door
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OwnDoor {
    Among,
    Between { from: Member, to: Member },
    Out(Member),
    In(Member),
}

/// Something directly inside an agent or a boundary that it made.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Member {
    Helper(Name),
    Boundary(Name),
}

/// What code asks for. Every wait is under a tag. If several have the same one, it means the newest.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Effect {
    Set {
        name: Name,
        #[serde(with = "serde_bytes")]
        value: Vec<u8>,
    },
    Delete {
        name: Name,
    },
    Append {
        list: Name,
        #[serde(with = "serde_bytes")]
        item: Vec<u8>,
    },
    /// Cuts so many items off the front of a list, or all if it has fewer.
    Cut {
        list: Name,
        items: u64,
    },

    Call(NewCall),
    /// A question to a person, whose answer may have `room` bytes.
    Ask {
        tag: Name,
        deadline: Time,
        #[serde(with = "serde_bytes")]
        question: Vec<u8>,
        room: u64,
    },
    Timer {
        tag: Name,
        at: Time,
    },
    /// Waits for the agent's next message inside this turn.
    Receive {
        tag: Name,
        deadline: Time,
    },
    /// Stops waiting. If the end of the wait was saved before, it still comes.
    Cancel {
        tag: Name,
    },

    Send {
        to: Recipient,
        #[serde(with = "serde_bytes")]
        text: Vec<u8>,
    },
    /// Makes an agent that ends with this one.
    Make {
        within: Within,
        new: NewAgent,
    },
    /// Makes a boundary inside this agent, which is deleted when it ends.
    MakeBoundary {
        name: Name,
        within: Within,
        limits: Limits,
    },
    /// Deletes one, with everything inside.
    DeleteBoundary {
        name: Name,
    },
    /// Opens or shuts a door in this agent or in a boundary that it made.
    Lock {
        within: Within,
        door: OwnDoor,
        lock: Lock,
    },
    /// Hands a tool that this agent has to a boundary that it made. If that is in another one, the
    /// other needs the tool first.
    Hand {
        to: Name,
        tool: Name,
    },
    TakeBack {
        from: Name,
        tool: Name,
    },
    /// Ends the agent itself, after this step.
    End,
    /// Ends a helper. Nothing happens if there is none with this name, since it may just have ended.
    EndHelper {
        name: Name,
    },
}

impl Effect {
    /// What it counts among the writes of its turn, which are kept apart until that is done.
    pub(crate) fn written(&self) -> u64 {
        match self {
            Self::Set { value: text, .. } | Self::Append { item: text, .. } => {
                limits::ROW + length(text)
            }
            Self::Delete { .. } | Self::Cut { .. } => limits::ROW,
            Self::Call(_)
            | Self::Ask { .. }
            | Self::Timer { .. }
            | Self::Receive { .. }
            | Self::Cancel { .. }
            | Self::Send { .. }
            | Self::Make { .. }
            | Self::End
            | Self::EndHelper { .. }
            | Self::MakeBoundary { .. }
            | Self::DeleteBoundary { .. }
            | Self::Hand { .. }
            | Self::TakeBack { .. }
            | Self::Lock { .. } => 0,
        }
    }

    pub(crate) fn bytes(&self) -> u64 {
        match self {
            Self::Call(call) => length(call.address.as_bytes()) + length(&call.content),
            Self::Set { value: text, .. }
            | Self::Append { item: text, .. }
            | Self::Ask { question: text, .. }
            | Self::Send { text, .. }
            | Self::Make {
                new: NewAgent { text, .. },
                ..
            } => length(text),
            Self::Delete { .. }
            | Self::Cut { .. }
            | Self::Timer { .. }
            | Self::Receive { .. }
            | Self::Cancel { .. }
            | Self::MakeBoundary { .. }
            | Self::DeleteBoundary { .. }
            | Self::Lock { .. }
            | Self::Hand { .. }
            | Self::TakeBack { .. }
            | Self::End
            | Self::EndHelper { .. } => 0,
        }
    }

    /// The name or tag it is about.
    pub(crate) fn name(&self) -> Option<&Name> {
        match self {
            Self::Set { name, .. }
            | Self::Delete { name }
            | Self::Append { list: name, .. }
            | Self::Cut { list: name, .. }
            | Self::Call(NewCall { tag: name, .. })
            | Self::Ask { tag: name, .. }
            | Self::Timer { tag: name, .. }
            | Self::Receive { tag: name, .. }
            | Self::Cancel { tag: name }
            | Self::Make {
                new: NewAgent { name, .. },
                ..
            }
            | Self::Send {
                to: Recipient::Helper(name),
                ..
            }
            | Self::EndHelper { name }
            | Self::MakeBoundary { name, .. }
            | Self::DeleteBoundary { name } => Some(name),
            // A tool with another name isn't there.
            Self::Send {
                to: Recipient::Agent(_),
                ..
            }
            | Self::Lock { .. }
            | Self::Hand { .. }
            | Self::TakeBack { .. }
            | Self::End => None,
        }
    }
}
