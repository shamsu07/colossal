//! What a record is about to change.
//!
//! A transition writes here, and nothing reaches the rows before the whole record is accepted. So a
//! refused record changes nothing, whatever it had done by then. Everything is counted here too:
//! the bytes of agents and boundaries follow from their rows, and an agent's row among the tasks and
//! the users of its programs from its head.

use crate::toolbox::Found;
use std::collections::BTreeMap;
use std::io;
use std::mem;
use std::ops::Range;

use crate::agent::Agent;
use crate::apply::Applied;
use crate::budget::Budget;
use crate::ids::{AgentRef, BoundaryId, Place, RecordNumber, Time};
use crate::key::{Key, Part};
use crate::limits;
use crate::receipt::Fate;
use crate::rows::{Row, Rows, merge, read, read_known};
use crate::state;
use crate::task::Task;
use crate::tree;

/// None deletes the row.
pub(crate) type Written = BTreeMap<Key, Option<Row>>;

#[derive(Clone)]
pub(crate) struct Changes<'a> {
    below: &'a dyn Rows,
    written: Written,
    /// By how much the rows of each grew and shrank since [`count_bytes`](Self::count_bytes).
    uncounted: BTreeMap<Place, Growth>,
    /// What was deleted and replaced so far: the bytes, and [`limits::ROW`] for each row.
    pub(crate) effort: u64,
    /// The number of the record.
    pub(crate) number: RecordNumber,
    pub(crate) now: Time,
    /// See [`Applied`].
    pub(crate) look_again: bool,
    /// All tools of the boundary that a call without a tool's name was made in.
    pub(crate) tools: Option<(BoundaryId, Vec<Found>)>,
}

/// Whether there may be more to do after one go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rest {
    Nothing,
    Something,
}

#[derive(Clone, Copy, Default)]
struct Growth {
    added: u64,
    removed: u64,
}

impl Growth {
    fn on(self, bytes: u64) -> u64 {
        bytes + self.added - self.removed
    }
}

impl<'a> Changes<'a> {
    pub(crate) fn new(below: &'a dyn Rows, number: RecordNumber, time: Time) -> io::Result<Self> {
        let clock: Option<Time> = read(below, &Key::Clock)?;
        let mut changes = Self {
            below,
            written: BTreeMap::new(),
            uncounted: BTreeMap::new(),
            effort: 0,
            number,
            now: clock.map_or(time, |clock| clock.max(time)),
            look_again: false,
            tools: None,
        };
        if clock != Some(changes.now) {
            changes.write(Key::Clock, changes.now)?;
        }
        Ok(changes)
    }

    /// What to write, and what the leader has to know of it.
    pub(crate) fn finish(mut self) -> io::Result<(Written, Applied)> {
        self.count_bytes()?;
        let mut applied = Applied {
            look_again: self.look_again,
            ..Applied::default()
        };
        for (key, row) in &self.written {
            match (key, row) {
                (Key::Task(task), Some(_)) => applied.tasks.push(task.clone()),
                (Key::Request(caller, id), Some(Row::Receipt(receipt)))
                    if receipt.fate != Fate::Waiting =>
                {
                    applied.settled.push((*caller, *id));
                }
                (Key::Task(_), None)
                | (
                    Key::Clock
                    | Key::HashKey
                    | Key::Boundary(..)
                    | Key::Request(..)
                    | Key::Address(_)
                    | Key::Agent(..),
                    _,
                ) => {}
            }
        }
        Ok((self.written, applied))
    }

    pub(crate) fn write(&mut self, key: Key, content: impl Into<Row>) -> io::Result<()> {
        self.put(key, content.into())
    }

    /// Changes a row that others say is there.
    pub(crate) fn update<T>(&mut self, key: Key, change: impl FnOnce(&mut T)) -> io::Result<()>
    where
        T: TryFrom<Row, Error = io::Error> + Into<Row>,
    {
        let mut content = read_known(self, &key)?;
        change(&mut content);
        self.write(key, content)
    }

    /// Changes the head of an agent, and with it whether the agent is among the tasks and the users
    /// of a program. Don't change one that was read before another transition ran.
    pub(crate) fn update_agent(
        &mut self,
        agent: AgentRef,
        change: impl FnOnce(&mut Agent),
    ) -> io::Result<()> {
        let mut head = state::agent(self, agent)?;
        let was_ready = head.is_ready();
        change(&mut head);
        let task = Key::Task(Task::Step(agent));
        if head.is_ready() {
            self.write(task, ())?;
        } else if was_ready {
            self.delete(&task)?;
        }
        self.write(Key::Agent(agent, Part::Head), head)
    }

    /// Deletes rows with these keys until the record has deleted as much as it may in passing.
    pub(crate) fn delete_some(&mut self, keys: &Range<Key>) -> io::Result<Rest> {
        self.delete_until(limits::BYTES_AT_ONCE, keys)
    }

    pub(crate) fn delete_all(&mut self, keys: &Range<Key>) -> io::Result<()> {
        self.delete_until(u64::MAX, keys).map(drop)
    }

    fn delete_until(&mut self, most: u64, keys: &Range<Key>) -> io::Result<Rest> {
        let mut effort = self.effort;
        let mut found = Vec::new();
        let mut rows = self.scan(&keys.start..&keys.end);
        let rest = loop {
            if effort >= most {
                break Rest::Something;
            }
            let Some(row) = rows.next() else {
                break Rest::Nothing;
            };
            let (key, row) = row?;
            let bytes = key.bytes(&row);
            effort += limits::ROW + bytes;
            found.push((key, bytes));
        };
        drop(rows);
        self.effort = effort;
        for (key, bytes) in found {
            self.count(&key, 0, bytes);
            self.written.insert(key, None);
        }
        Ok(rest)
    }

    /// Deletes rows of one owner that hold so many bytes together, without reading them.
    pub(crate) fn delete_unread(&mut self, keys: impl Iterator<Item = Key>, bytes: u64) {
        let mut bytes = bytes;
        for key in keys {
            self.count(&key, 0, mem::take(&mut bytes));
            self.written.insert(key, None);
        }
    }

    /// Brings the bytes of agents and boundaries up to date with the rows.
    pub(crate) fn count_bytes(&mut self) -> io::Result<()> {
        for (place, growth) in mem::take(&mut self.uncounted) {
            if growth.added == growth.removed {
                continue;
            }
            if let Place::Agent(_) = place {
                self.update(place.head(), |agent: &mut Agent| {
                    agent.bytes = growth.on(agent.bytes);
                })?;
            }
            self.update_budgets(place, |budget| budget.bytes = growth.on(budget.bytes))?;
        }
        Ok(())
    }

    /// Changes the budgets of `place` and of everything around it.
    pub(crate) fn update_budgets(
        &mut self,
        place: Place,
        change: impl Fn(&mut Budget),
    ) -> io::Result<()> {
        for (level, mut head) in tree::levels(self, place)? {
            change(head.budget_mut());
            self.write(level.head(), head)?;
        }
        Ok(())
    }

    fn change(&mut self, key: Key, row: Option<Row>) -> io::Result<()> {
        if key.owner().is_some() {
            let before = self.get(&key)?.map_or(0, |row| key.bytes(&row));
            self.count(&key, row.as_ref().map_or(0, |row| key.bytes(row)), before);
            if before > 0 {
                self.effort += limits::ROW + before;
            }
        }
        self.written.insert(key, row);
        Ok(())
    }

    fn count(&mut self, key: &Key, added: u64, removed: u64) {
        if let Some(place) = key.owner() {
            let growth = self.uncounted.entry(place).or_default();
            growth.added += added;
            growth.removed += removed;
        }
    }
}

/// The state as it will be.
impl Rows for Changes<'_> {
    fn get(&self, key: &Key) -> io::Result<Option<Row>> {
        match self.written.get(key) {
            Some(row) => Ok(row.clone()),
            None => self.below.get(key),
        }
    }

    fn scan(&self, keys: Range<&Key>) -> Box<dyn Iterator<Item = io::Result<(Key, Row)>> + '_> {
        let written = self.written.range::<Key, _>(keys.clone());
        let written = written.map(|(key, row)| (key.clone(), row.clone()));
        Box::new(merge(self.below.scan(keys), written))
    }

    fn put(&mut self, key: Key, row: Row) -> io::Result<()> {
        self.change(key, Some(row))
    }

    fn delete(&mut self, key: &Key) -> io::Result<()> {
        self.change(key.clone(), None)
    }
}
