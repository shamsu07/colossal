//! What is kept of an agent, but for its values, waits and calls.

use serde::{Deserialize, Serialize};

use crate::budget::{Budget, Limits};
use crate::error::Breach;
use crate::event::{Event, Recipient};
use crate::ids::{
    AgentRef, BoundaryId, CodeVersion, Digest, EffectId, Micros, Money, Name, Seed, StepNumber,
    Time, TurnNumber,
};
use crate::program::ProgramRef;
use crate::walls::Lock;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Agent {
    /// What its maker calls it, or the people outside who made it.
    pub name: Name,
    pub boundary: BoundaryId,
    /// The agent that made it as its helper.
    pub maker: Option<AgentRef>,
    /// Its next turn runs the version that is current then.
    pub program: ProgramRef,
    /// The last turn begun, 0 before the first.
    pub turn: TurnNumber,
    pub stage: Stage,
    /// Set while it takes no steps. Events still arrive.
    pub held: Option<Held>,
    /// When its next step may run, if there is something for it to do.
    pub next: Option<When>,
    /// Failed turns in a row.
    pub failed: u8,
    /// So many events are tried one at a time, because a first step failed on them together.
    pub alone: u32,
    /// Numbers its events, and the messages that wait with it.
    pub next_number: u64,
    pub inbox: Inbox,
    pub waits: u32,
    pub calls: u32,
    /// Its live helpers and the boundaries it made.
    pub inside: u32,
    /// The same, with those that ended or are being deleted. They still count here, so this row stays
    /// until theirs are gone.
    pub made: u32,
    /// Whether these may write to each other.
    pub among: Lock,
    /// Room set aside for answers. It is part of `bytes`.
    pub owed: u64,
    /// The size of all its own rows.
    pub bytes: u64,
    pub budget: Budget,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Inbox {
    pub events: u32,
    /// How many of the events are messages. Only these are limited, since answers have had room set
    /// aside.
    pub messages: u32,
    pub message_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Stage {
    /// No turn is open.
    Idle,
    Open(OpenTurn),
    /// Its rows go after a while, its calls when they are settled.
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OpenTurn {
    /// The version it began with, and stays on.
    pub code: CodeVersion,
    /// How often that had been made anew when the last step was accepted.
    pub rebuilt: u32,
    /// The last step accepted.
    pub step: StepNumber,
    /// How many events wait for the next step.
    pub events: u32,
    /// The processor time of its steps, which is what running it again takes.
    pub ran: Micros,
    /// The bytes of its saved steps.
    pub saved: u64,
    /// What they set, appended, deleted and cut: the bytes, and [`limits::ROW`] for each.
    pub written: u64,
    /// How many requests from outside it has taken in.
    pub requests: u32,
    /// The longest chain of messages that led to it.
    pub chain: u16,
    /// The wait for the next message, if the code asked for it.
    pub receiving: Option<EffectId>,
    /// The longest request that it made, and the newest of those. Its row stays when its call has
    /// ended, because the next one mostly repeats it and is saved as what is new in it.
    pub longest: Option<Longest>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Longest {
    pub call: EffectId,
    /// Of its content.
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum When {
    Now,
    /// A level that would be over its limit on steps gave it this time. So many levels further in
    /// have let it pass.
    Later {
        time: Time,
        passed: usize,
    },
}

/// Why an agent takes no steps until someone resumes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Held {
    ByPerson,
    FailedTurns,
    /// This step ended its worker twice.
    Crashed,
    /// The open turn asked for something else when it ran again.
    Diverged,
    /// Its program doesn't load, as may happen on the engine of another release.
    NotLoaded,
}

impl Agent {
    pub(crate) fn new(
        name: Name,
        boundary: BoundaryId,
        maker: Option<AgentRef>,
        program: ProgramRef,
        limits: Limits,
    ) -> Self {
        Self {
            name,
            boundary,
            maker,
            program,
            turn: TurnNumber(0),
            stage: Stage::Idle,
            held: None,
            next: None,
            failed: 0,
            alone: 0,
            next_number: 0,
            inbox: Inbox::default(),
            waits: 0,
            calls: 0,
            inside: 0,
            made: 0,
            among: Lock::Shut,
            owed: 0,
            bytes: 0,
            budget: Budget::new(limits),
        }
    }

    /// Whether its next step may run now, as far as the agent goes.
    pub fn is_ready(&self) -> bool {
        self.next == Some(When::Now)
    }

    /// Whether there is something for its next step to do.
    pub(crate) fn has_work(&self) -> bool {
        let events = match self.stage {
            Stage::Idle => self.inbox.events,
            Stage::Open(turn) => turn.events,
            Stage::Ended => 0,
        };
        self.held.is_none() && events > 0
    }

    /// The turn and step that come next.
    pub fn next_step(&self) -> (TurnNumber, StepNumber) {
        match self.stage {
            Stage::Open(turn) => (self.turn, turn.step.next()),
            Stage::Idle | Stage::Ended => (self.turn.next(), StepNumber(1)),
        }
    }
}

/// What the code could see in a step that doesn't follow from the rows, or only did at that moment.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Given {
    pub code: CodeVersion,
    pub time: Time,
    pub seed: Seed,
    pub left: Left,
    /// In a turn's first step, what the agent still waited for from earlier turns. Empty in the
    /// others, for which it follows.
    pub waits: Vec<Waiting>,
}

/// An open wait, as the code sees it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Waiting {
    pub wait: EffectId,
    pub tag: Name,
}

/// What was left of an agent's limits when a step began.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Left {
    /// At the level and in the period with the least.
    pub money: Money,
    /// At the level with the least.
    pub bytes: u64,
    /// Processor time, until the turn is too long to run again.
    pub time: Micros,
    /// The bytes that the steps of the turn may still hold.
    pub steps: u64,
    /// What the turn may still set and append, each with [`limits::ROW`] on top.
    pub writes: u64,
}

/// A step of an open or a failed turn. With the state and the writes of the steps before, it gives a
/// fresh copy of the code exactly what the step was given.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SavedStep {
    pub given: Given,
    pub events: Vec<Event>,
    pub deeds: Vec<Deed>,
    /// The hash of what it asked for, to compare when it runs again.
    pub digest: Digest,
}

/// What a step did, except for its writes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Deed {
    /// Called, asked, set a timer, or asked for the next message.
    Waited(Waiting),
    Cancelled {
        wait: EffectId,
    },
    Sent {
        to: Recipient,
    },
    Made {
        name: Name,
        helper: AgentRef,
    },
    Ended {
        agent: AgentRef,
    },
    MadeBoundary {
        boundary: BoundaryId,
    },
    DeletedBoundary {
        boundary: BoundaryId,
    },
    TurnedLock,
    Handed {
        boundary: BoundaryId,
    },
    TookBack {
        boundary: BoundaryId,
    },
}

/// A turn that was put aside. Its steps are kept beside it, and say what it did before.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Failure {
    pub reason: Reason,
    /// What the failed step was working on.
    pub events: Vec<Event>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Reason {
    /// The code's own error, cut to [`limits::REASON`](crate::limits::REASON).
    Threw(String),
    Broke(Breach),
    /// A person ended it.
    Ended,
    /// The version that it ran is gone.
    Outdated,
    /// On the engine that runs it now, it came to something else than on the one before.
    OtherEngine,
}

/// A list's items are numbered as they are added and keep their numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Span {
    /// The first item that wasn't cut off.
    pub start: u64,
    /// The next item's number.
    pub end: u64,
}

impl Span {
    pub fn len(self) -> u64 {
        self.end - self.start
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }
}
