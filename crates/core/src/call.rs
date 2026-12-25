//! What an agent waits for, and the calls behind it.
//!
//! The two are apart because they end apart. A wait ends once, by the first thing that ends it. A
//! call ends when its last attempt is settled, which may be long after nobody waits any more.

use serde::{Deserialize, Serialize};

use crate::event::length;
use crate::ids::{Attempt, CallName, GatewayId, Millis, Money, Name, Time};
use crate::task::{Due, Task};

/// Exists for as long as the wait is open.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Wait {
    pub tag: Name,
    pub deadline: Time,
    /// Set aside for the longest answer allowed.
    pub room: u64,
    /// The chain of the turn that waits. See [`Queued`](crate::Queued).
    pub chain: u16,
    pub on: WaitOn,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WaitOn {
    Call,
    /// A person's answer to this question.
    Person(#[serde(with = "serde_bytes")] Vec<u8>),
    /// The agent's next message, which else would wait for the next turn.
    Message,
    Timer,
}

impl Wait {
    pub(crate) fn bytes(&self) -> u64 {
        let question = match &self.on {
            WaitOn::Person(question) => length(question),
            WaitOn::Call | WaitOn::Message | WaitOn::Timer => 0,
        };
        length(self.tag.0.as_bytes()) + question + self.room
    }
}

/// What a call may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Terms {
    pub sending: Sending,
    /// The most that one attempt can cost.
    pub worst: Money,
    /// The longest answer allowed, in bytes.
    pub room: u64,
}

/// How often a call may go out, the least first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Sending {
    /// Never a second time, whatever became of the first.
    Once,
    /// As `Repeat`, and the provider gets the call's name as its key against doubles.
    Keyed,
    /// Again after a loss or a fault, with new money.
    Repeat,
}

/// What a call sends, and where.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolRequest {
    pub tool: Name,
    pub address: String,
    /// The method, headers and body, as the runtime encodes them.
    #[serde(with = "serde_bytes")]
    pub content: Vec<u8>,
}

impl ToolRequest {
    pub(crate) fn bytes(&self) -> u64 {
        let texts = [
            self.tool.0.as_bytes(),
            self.address.as_bytes(),
            &self.content,
        ];
        texts.into_iter().map(length).sum()
    }
}

/// Exists until its last attempt is settled. Its request is a row of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Call {
    pub terms: Terms,
    /// The number of the last attempt that money was set aside for, 0 before the first.
    pub attempt: u32,
    /// Whether its wait is still open.
    pub wanted: bool,
    /// Whether an attempt was lost before.
    pub was_lost: bool,
    pub state: CallState,
}

/// Where a call's last attempt is. `since` is when its money was set aside, which says whose day
/// and month it counts in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallState {
    /// Nothing is out and nothing set aside. It is tried at this time.
    Paused { until: Time },
    /// A `once` call that no gateway may send yet.
    Ready { since: Time },
    /// A `repeat` or `keyed` call that may be at the provider.
    Sent { since: Time },
    /// A `once` call that this gateway may have sent.
    Claimed { since: Time, gateway: GatewayId },
    /// A `once` call whose gateway is gone, so nobody can tell whether it was sent.
    Unknown { since: Time },
}

impl Call {
    /// The money that is set aside, and since when.
    pub fn held(&self) -> Option<(Money, Time)> {
        match self.state {
            CallState::Paused { .. } => None,
            CallState::Ready { since }
            | CallState::Sent { since }
            | CallState::Claimed { since, .. }
            | CallState::Unknown { since } => Some((self.terms.worst, since)),
        }
    }

    /// What the leader has to do about it. It is the call's one row among the tasks.
    pub fn task(&self, name: CallName) -> Option<Task> {
        let attempt = Attempt {
            call: name,
            number: self.attempt,
        };
        match self.state {
            CallState::Paused { until } => Some(Task::Wake(until, Due::Retry(name))),
            CallState::Ready { .. } => Some(Task::Claim(attempt)),
            CallState::Sent { .. } | CallState::Claimed { .. } if self.wanted => {
                Some(Task::Send(attempt))
            }
            CallState::Sent { .. } | CallState::Claimed { .. } => Some(Task::Stop(attempt)),
            CallState::Unknown { .. } => None,
        }
    }

    /// How long to wait after a fault: twice as long after each attempt.
    pub(crate) fn pause(&self) -> Millis {
        let doublings = self.attempt.saturating_sub(1).min(6);
        Millis((1_000 << doublings).min(60_000))
    }

    /// How long to wait after a loss. The first may come from a change of leader, so the call goes
    /// out again at once. After that it is as likely the provider, and every attempt is paid for.
    pub(crate) fn pause_after_loss(&self) -> Millis {
        if self.was_lost {
            self.pause()
        } else {
            Millis(0)
        }
    }
}

/// What became of an attempt.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Evidence {
    /// The provider answered, whatever it said.
    Answered {
        #[serde(with = "serde_bytes")]
        answer: Vec<u8>,
        cost: Money,
    },
    /// The call surely did not happen: it never left, or the provider said so. The provider asks
    /// for a pause of at least `pause`.
    Failed { cost: Money, pause: Millis },
    /// The connection or the gateway is gone, and with it the answer. For a `once` call this may
    /// only be said when its gateway can surely send no more.
    Lost,
    /// The tool's own look-up, or a person, found that an `Unknown` call did not happen, and what
    /// was charged all the same.
    NotDone { cost: Money },
}
