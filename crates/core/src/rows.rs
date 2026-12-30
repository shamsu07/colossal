//! The state as rows, ordered by their keys, in a store that this crate knows nothing about.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io;
use std::ops::Range;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::agent::{Agent, Deed, Failure, SavedStep, Span, Waiting};
use crate::boundary::Boundary;
use crate::call::{Call, ToolRequest, Wait};
use crate::event::{Body, Event, Outgoing, Queued, Share, length};
use crate::ids::{AgentRef, BoundaryId, EffectId, RecordNumber, Time};
use crate::key::{Key, Part};
use crate::names::HashKey;
use crate::people::{Look, Person};
use crate::program::{Program, Version};
use crate::receipt::Receipt;
use crate::toolbox::{Handed, Line, OwnTool};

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

/// What a row counts for its key and its fields of fixed size.
pub(crate) const ROW: u64 = 64;

/// The same for a boundary that was made with a name, and its head.
const BOUNDARY: u64 = 8 * ROW;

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
    // Heads are much larger than the rest, and read many times for each record. So they are shared
    // instead of copied.
    Boundary(Arc<Boundary>),
    HashKey(HashKey),
    /// One that has a name for its maker.
    Made(BoundaryId),
    Helper(AgentRef),
    Program(Program),
    Version(Version),
    Tool(OwnTool),
    Handed(Handed),
    Person(Person),
    Look(Look),
    Receipt(Receipt),
    Birth(RecordNumber),
    Agent(Arc<Agent>),
    Call(Call),
    Request(ToolRequest),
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

impl From<Boundary> for Row {
    fn from(boundary: Boundary) -> Self {
        Arc::new(boundary).into()
    }
}

impl TryFrom<Row> for Boundary {
    type Error = io::Error;

    fn try_from(row: Row) -> io::Result<Self> {
        Arc::try_from(row).map(Arc::unwrap_or_clone)
    }
}

impl From<Agent> for Row {
    fn from(agent: Agent) -> Self {
        Arc::new(agent).into()
    }
}

impl TryFrom<Row> for Agent {
    type Error = io::Error;

    fn try_from(row: Row) -> io::Result<Self> {
        Arc::try_from(row).map(Arc::unwrap_or_clone)
    }
}

impl Row {
    /// What the row counts for its agent or boundary, without the names in its key. Rows that are
    /// few or come with another that counts are free, and so are the kernel's own notes, which must
    /// never fail for want of room.
    pub fn bytes(&self) -> u64 {
        match self {
            Self::Time(_)
            | Self::HashKey(_)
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
            Self::Made(_) => BOUNDARY,
            Self::Tool(own) => ROW + own.tool.bytes(),
            Self::Handed(handed) => ROW + handed.accepted.as_ref().map_or(0, Line::bytes),
            Self::Person(person) => ROW + length(person.name.0.as_bytes()),
            Self::Request(request) => ROW + request.bytes(),
            Self::Wait(wait) => ROW + wait.bytes(),
            Self::Queued(queued) => ROW + queued.event.bytes(),
            Self::Outgoing(outgoing) => ROW + outgoing.to.bytes() + outgoing.body.bytes(),
            Self::Step(step) => ROW + step.bytes(),
            Self::Failure(failure) => failure.events.iter().map(Event::bytes).sum(),
            Self::Bytes(bytes) | Self::Draft(Some(bytes)) => ROW + length(bytes),
            Self::Draft(None)
            | Self::Span(_)
            | Self::Program(_)
            | Self::Version(_)
            | Self::Look(_)
            | Self::Helper(_) => ROW,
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
            Deed::Made { name, .. } => DEED + length(name.0.as_bytes()),
            Deed::Sent { to } => DEED + to.bytes(),
            Deed::Cancelled { .. }
            | Deed::Ended { .. }
            | Deed::MadeBoundary { .. }
            | Deed::DeletedBoundary { .. }
            | Deed::TurnedLock
            | Deed::Handed { .. }
            | Deed::TookBack { .. } => DEED,
        });
        events + waits + deeds.sum::<u64>()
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
pub fn merge<K: Ord, V>(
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Every row that is read, kept in memory or on its way to the disk is moved as a whole.
    #[test]
    fn a_row_and_its_key_stay_small_in_memory() {
        assert!(size_of::<Key>() <= 112, "{}", size_of::<Key>());
        assert!(size_of::<Row>() <= 192, "{}", size_of::<Row>());
    }
}
