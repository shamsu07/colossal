//! The keys of the rows.

use std::cmp::Reverse;
use std::ops::Range;

use crate::event::{Sender, length};
use crate::ids::{
    AgentId, AgentRef, BoundaryId, Caller, CodeVersion, EffectId, Name, Place, RecordNumber,
    RequestId, StepNumber, TurnNumber,
};
use crate::rows::{ROW, Row};
use crate::task::Task;
use crate::walls::Door;

/// The order of the variants and their fields is the order of the rows, and scans rely on it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key {
    /// The time of the last record.
    Clock,
    HashKey,
    Boundary(BoundaryId, Section),
    /// The receipt of a request.
    Request(Caller, RequestId),
    /// The birth of the agent that lives there.
    Address(AgentId),
    Agent(AgentRef, Part),
    Task(Task),
}

/// The rows of one boundary, side by side.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    Head,
    Program(Name),
    /// Of any of its programs.
    Version(CodeVersion),
    /// What a version was made of.
    Text(CodeVersion),
    Tool(Name),
    /// A tool of the boundary around this one.
    Handed(Name),
    /// Someone who is at home here.
    Person(RecordNumber),
    /// When someone above looked in.
    Look(Caller),
    /// What people call a boundary that they made in this one.
    Boundary(Name),
    /// An agent or boundary that has this one as the nearest around it.
    Member(Place),
    /// A door that is open for this one, which is directly inside.
    Door(Place, Box<Door>),
    /// A key for the boundary's tools, sealed by those who run the kernel.
    ToolKey(Name),
}

/// The rows of one agent, side by side.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Part {
    Head,
    /// Outlives everything else, because its money has to be settled.
    Call(EffectId),
    /// What a call sends, and where. The longest of an open turn stays until that ends.
    Request(EffectId),
    /// What a person was asked.
    Question(EffectId),
    Wait(EffectId),
    /// The newest wait with this tag.
    Tag(Name),
    /// By their numbers, the messages for a turn that hasn't begun.
    Inbox(u64),
    /// By their numbers, other events that came too late for the turn that asked for them.
    Late(u64),
    /// By their numbers, the ends of what the open turn waits for, and its messages that came back.
    /// Those that a turn ended without are for the next one, like the inbox.
    Event(TurnNumber, u64),
    Share(Sender),
    /// By receiver and number, the messages that wait with this agent.
    Outgoing(AgentRef, u64),
    /// What the agent calls a helper that it made.
    Helper(Name),
    /// What the agent calls a boundary that it made.
    Boundary(Name),
    /// A door that is open for this one, which is directly inside.
    Door(Place, Box<Door>),
    /// Of the open turn, and of turns put aside.
    Step(TurnNumber, StepNumber),
    Failure(TurnNumber),
    /// What a turn that is done said to those outside.
    Reply(TurnNumber),
    /// A request whose message the open turn took in.
    Taken(Caller, RequestId),
    Value(Name),
    List(Name),
    /// The items of a list by number. Those from its span's end on belong to the open turn.
    Item(Name, u64),
    /// What the open turn made of a value in this step. The newest one comes first, and counts.
    ValueDraft(Name, Reverse<StepNumber>),
    /// The same for a list.
    ListDraft(Name, Reverse<StepNumber>),
}

impl Key {
    /// Whose bytes the row counts towards. The head of a boundary counts nowhere.
    pub fn owner(&self) -> Option<Place> {
        match self {
            Self::Clock
            | Self::HashKey
            | Self::Boundary(_, Section::Head | Section::Look(_) | Section::Member(_))
            | Self::Request(..)
            | Self::Address(_)
            | Self::Task(_) => None,
            Self::Boundary(
                boundary,
                Section::Program(_)
                | Section::Version(_)
                | Section::Text(_)
                | Section::Tool(_)
                | Section::Handed(_)
                | Section::Person(_)
                | Section::Boundary(_)
                | Section::Door(..)
                | Section::ToolKey(_),
            ) => Some(Place::Boundary(*boundary)),
            Self::Agent(agent, _) => Some(Place::Agent(*agent)),
        }
    }

    /// How many bytes it counts there with this content.
    pub fn bytes(&self, row: &Row) -> u64 {
        let name = match self {
            // Its row is empty like others that count nothing.
            Self::Boundary(_, Section::Door(..)) | Self::Agent(_, Part::Door(..)) => return ROW,
            Self::Clock
            | Self::HashKey
            | Self::Request(..)
            | Self::Address(_)
            | Self::Task(_)
            | Self::Boundary(
                _,
                Section::Head
                | Section::Version(_)
                | Section::Text(_)
                | Section::Person(_)
                | Section::Look(_)
                | Section::Member(_),
            ) => 0,
            Self::Boundary(
                _,
                Section::Program(name)
                | Section::Tool(name)
                | Section::Handed(name)
                | Section::Boundary(name)
                | Section::ToolKey(name),
            ) => length(name.0.as_bytes()),
            Self::Agent(_, part) => part.bytes(),
        };
        match row.bytes() {
            0 => 0,
            content => name + content,
        }
    }
}

impl Place {
    /// The row that says it is there.
    pub(crate) fn head(self) -> Key {
        match self {
            Self::Boundary(id) => Key::Boundary(id, Section::Head),
            Self::Agent(agent) => Key::Agent(agent, Part::Head),
        }
    }
}

impl BoundaryId {
    /// All its rows from this one on.
    pub(crate) fn rows_from(self, first: Section) -> Range<Key> {
        let next = Self(self.0 + 1);
        Key::Boundary(self, first)..Key::Boundary(next, Section::Head)
    }
}

impl AgentRef {
    pub(crate) fn rows(self, parts: Range<Part>) -> Range<Key> {
        Key::Agent(self, parts.start)..Key::Agent(self, parts.end)
    }

    /// All its rows from this one on.
    pub(crate) fn rows_from(self, first: Part) -> Range<Key> {
        let next = Self {
            birth: RecordNumber(self.birth.0 + 1),
            ..self
        };
        Key::Agent(self, first)..Key::Agent(next, Part::Head)
    }
}

impl Part {
    /// The steps of one turn.
    pub(crate) fn steps(turn: TurnNumber) -> Range<Self> {
        Self::Step(turn, StepNumber(0))..Self::Step(turn.next(), StepNumber(0))
    }

    /// What the names in it count.
    pub fn bytes(&self) -> u64 {
        match self {
            Self::Helper(name)
            | Self::Boundary(name)
            | Self::Value(name)
            | Self::List(name)
            | Self::Item(name, _)
            | Self::ValueDraft(name, _)
            | Self::ListDraft(name, _) => length(name.0.as_bytes()),
            Self::Head
            | Self::Call(_)
            | Self::Request(_)
            | Self::Question(_)
            | Self::Wait(_)
            | Self::Tag(_)
            | Self::Inbox(_)
            | Self::Late(_)
            | Self::Event(..)
            | Self::Share(_)
            | Self::Outgoing(..)
            | Self::Door(..)
            | Self::Step(..)
            | Self::Failure(_)
            | Self::Reply(_)
            | Self::Taken(..) => 0,
        }
    }
}
