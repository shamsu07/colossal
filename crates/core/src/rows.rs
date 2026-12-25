//! The state as rows, ordered by their keys, in a store that this crate knows nothing about.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::agent::{Agent, Deed, Failure, SavedStep, Span, Waiting};
use crate::boundary::Boundary;
use crate::call::{Call, Wait};
use crate::event::{Body, Event, Outgoing, Queued, Sender, Share, length};
use crate::ids::{
    AgentId, AgentRef, BoundaryId, Caller, Digest, EffectId, Name, RecordNumber, RequestId,
    StepNumber, Time, TurnNumber,
};
use crate::task::Task;

/// Where the state is kept. A store that fails returns the error, and never an answer that it isn't
/// sure of, since replicas would then differ.
pub trait Rows {
    fn get(&self, key: &Key) -> io::Result<Option<Row>>;

    /// The rows with these keys, in their order. The range begins and ends within the rows of one
    /// address, or within the tasks.
    fn scan(&self, keys: Range<&Key>) -> Box<dyn Iterator<Item = io::Result<(Key, Row)>> + '_>;

    fn put(&mut self, key: Key, row: Row) -> io::Result<()>;

    fn delete(&mut self, key: &Key) -> io::Result<()>;
}

/// The order of the variants and their fields is the order of the rows, and scans rely on it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key {
    /// The time of the last record.
    Clock,
    Boundary(BoundaryId),
    /// The receipt of a request.
    Request(Caller, RequestId),
    /// The birth of the agent that lives there.
    Address(AgentId),
    Agent(AgentRef, Part),
    Task(Task),
}

/// The rows of one agent, side by side.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Part {
    Head,
    /// Outlives everything else, because its money has to be settled.
    Call(EffectId),
    /// What a call asks for.
    Request(EffectId),
    Wait(EffectId),
    /// The newest wait with this tag.
    Tag(Name),
    /// By their numbers, the events for a turn that hasn't begun.
    Inbox(u64),
    /// By their numbers, the events for the open turn.
    Event(u64),
    Share(Sender),
    /// By receiver and number, the messages that wait with this agent.
    Outgoing(AgentRef, u64),
    Helper(AgentRef),
    /// Of the open turn, and of turns put aside.
    Step(TurnNumber, StepNumber),
    Failure(TurnNumber),
    Value(Name),
    List(Name),
    /// The items of a list by number. Those from its span's end on belong to the open turn.
    Item(Name, u64),
    /// What the open turn made of a value in this step; the last one counts.
    ValueDraft(Name, StepNumber),
    /// What the open turn made of a list in this step; the last one counts.
    ListDraft(Name, StepNumber),
}

/// The proof that a request was accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Receipt {
    pub record: RecordNumber,
    pub digest: Digest,
}

/// What a row counts for its key and its fields of fixed size.
pub(crate) const ROW: u64 = 64;

/// Declares the kinds of rows, and turns each kind's content into a row and back.
macro_rules! rows {
    ($($(#[$note:meta])* $kind:ident($content:ty),)*) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum Row {
            $($(#[$note])* $kind($content),)*
        }

        $(
            impl From<$content> for Row {
                fn from(content: $content) -> Self {
                    Self::$kind(content)
                }
            }

            impl TryFrom<Row> for $content {
                type Error = io::Error;

                fn try_from(row: Row) -> io::Result<Self> {
                    match row {
                        Row::$kind(content) => Ok(content),
                        other => Err(damaged(&format!("{other:?} in the wrong place"))),
                    }
                }
            }
        )*
    };
}

rows! {
    Time(Time),
    Boundary(Boundary),
    Receipt(Receipt),
    Birth(RecordNumber),
    Agent(Agent),
    Call(Call),
    Wait(Wait),
    Effect(EffectId),
    Queued(Queued),
    Share(Share),
    Outgoing(Outgoing),
    Step(SavedStep),
    Failure(Failure),
    #[serde(with = "serde_bytes")]
    Bytes(Vec<u8>),
    /// None is a deletion.
    #[serde(with = "serde_bytes")]
    Draft(Option<Vec<u8>>),
    Span(Span),
    /// The key says it all.
    Mark(()),
}

impl Row {
    /// What the row counts towards its agent's bytes, without the names in its key. Rows that are
    /// few or come with another that counts are free, and so are the kernel's own notes, which must
    /// never fail for want of room.
    pub fn bytes(&self) -> u64 {
        match self {
            Self::Time(_)
            | Self::Boundary(_)
            | Self::Receipt(_)
            | Self::Birth(_)
            | Self::Agent(_)
            | Self::Call(_)
            | Self::Effect(_)
            | Self::Share(_)
            | Self::Mark(())
            | Self::Outgoing(Outgoing {
                body: Body::HelperFailed(_),
                ..
            }) => 0,
            Self::Wait(wait) => ROW + wait.bytes(),
            Self::Queued(queued) => ROW + queued.event.bytes(),
            Self::Outgoing(outgoing) => ROW + outgoing.body.bytes(),
            Self::Step(step) => ROW + step.bytes(),
            Self::Failure(failure) => failure.events.iter().map(Event::bytes).sum(),
            Self::Bytes(bytes) | Self::Draft(Some(bytes)) => ROW + length(bytes),
            Self::Draft(None) | Self::Span(_) => ROW,
        }
    }
}

impl SavedStep {
    fn bytes(&self) -> u64 {
        /// For one of its deeds or waits.
        const DEED: u64 = 32;
        let waiting = |waiting: &Waiting| DEED + length(waiting.tag.0.as_bytes());
        let events: u64 = self.events.iter().map(Event::bytes).sum();
        let waits: u64 = self.given.waits.iter().map(waiting).sum();
        let deeds = self.deeds.iter().map(|deed| match deed {
            Deed::Waited(wait) => waiting(wait),
            Deed::Cancelled { .. } | Deed::Sent { .. } | Deed::Made { .. } | Deed::Ended { .. } => {
                DEED
            }
        });
        events + waits + deeds.sum::<u64>()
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

    /// What the row's key counts towards its agent's bytes.
    pub fn bytes(&self) -> u64 {
        match self {
            Self::Value(name)
            | Self::List(name)
            | Self::Item(name, _)
            | Self::ValueDraft(name, _)
            | Self::ListDraft(name, _) => length(name.0.as_bytes()),
            Self::Head
            | Self::Call(_)
            | Self::Request(_)
            | Self::Wait(_)
            | Self::Tag(_)
            | Self::Inbox(_)
            | Self::Event(_)
            | Self::Share(_)
            | Self::Outgoing(..)
            | Self::Helper(_)
            | Self::Step(..)
            | Self::Failure(_) => 0,
        }
    }
}

/// A state in memory, as tests and small tools need it.
impl Rows for BTreeMap<Key, Row> {
    fn get(&self, key: &Key) -> io::Result<Option<Row>> {
        Ok(self.get(key).cloned())
    }

    fn scan(&self, keys: Range<&Key>) -> Box<dyn Iterator<Item = io::Result<(Key, Row)>> + '_> {
        let rows = self.range::<Key, _>(keys);
        Box::new(rows.map(|(key, row)| Ok((key.clone(), row.clone()))))
    }

    fn put(&mut self, key: Key, row: Row) -> io::Result<()> {
        self.insert(key, row);
        Ok(())
    }

    fn delete(&mut self, key: &Key) -> io::Result<()> {
        self.remove(key);
        Ok(())
    }
}

pub(crate) fn damaged(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

pub(crate) fn read<T>(rows: &dyn Rows, key: &Key) -> io::Result<Option<T>>
where
    T: TryFrom<Row, Error = io::Error>,
{
    rows.get(key)?.map(T::try_from).transpose()
}

/// Reads a row that others say is there.
pub(crate) fn read_known<T>(rows: &dyn Rows, key: &Key) -> io::Result<T>
where
    T: TryFrom<Row, Error = io::Error>,
{
    read(rows, key)?.ok_or_else(|| damaged(&format!("{key:?} is missing")))
}

/// The rows with these keys, for as long as `pick` finds in a key what it wants.
pub(crate) fn walk<'a, K, T, F>(
    rows: &'a dyn Rows,
    keys: Range<&Key>,
    pick: F,
) -> impl Iterator<Item = io::Result<(K, T)>> + use<'a, K, T, F>
where
    T: TryFrom<Row, Error = io::Error>,
    F: Fn(Key) -> Option<K>,
{
    rows.scan(keys).map_while(move |row| match row {
        Ok((key, row)) => pick(key).map(|picked| Ok((picked, T::try_from(row)?))),
        Err(error) => Some(Err(error)),
    })
}

/// Rows with changes on top, where None deletes. Both are in the order of their keys.
pub(crate) fn merge<K: Ord, V>(
    rows: impl Iterator<Item = io::Result<(K, V)>>,
    changes: impl Iterator<Item = (K, Option<V>)>,
) -> impl Iterator<Item = io::Result<(K, V)>> {
    let mut rows = rows.peekable();
    let mut changes = changes.peekable();
    std::iter::from_fn(move || {
        loop {
            let order = match (rows.peek(), changes.peek()) {
                (Some(Ok((row, _))), Some((change, _))) => row.cmp(change),
                (Some(_), _) => Ordering::Less,
                (None, _) => Ordering::Greater,
            };
            if order.is_lt() {
                return rows.next();
            }
            if order.is_eq() {
                rows.next();
            }
            let (key, change) = changes.next()?;
            if let Some(value) = change {
                return Some(Ok((key, value)));
            }
        }
    })
}

/// As [`walk`], within the rows of one agent.
pub(crate) fn walk_agent<K, T, F>(
    rows: &dyn Rows,
    keys: Range<Key>,
    pick: F,
) -> impl Iterator<Item = io::Result<(K, T)>>
where
    T: TryFrom<Row, Error = io::Error>,
    F: Fn(Part) -> Option<K>,
{
    walk(rows, &keys.start..&keys.end, move |key| {
        if let Key::Agent(_, part) = key {
            pick(part)
        } else {
            None
        }
    })
}
