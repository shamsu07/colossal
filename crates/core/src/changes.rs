//! What a record is about to change.
//!
//! A transition writes here, and nothing reaches the rows before the whole record is accepted. So a
//! refused record changes nothing, whatever it had done by then. Everything is counted here too:
//! the bytes of agents and boundaries follow from their rows, and an agent's row among the tasks and
//! the users of its programs from its head.

use std::collections::BTreeMap;
use std::io;
use std::mem;
use std::ops::Range;

use crate::agent::Agent;
use crate::apply::Applied;
use crate::boundary::Boundary;
use crate::ids::{AgentRef, Place, RecordNumber, Time};
use crate::key::{Key, Part, Section};
use crate::receipt::Fate;
use crate::rows::{Row, Rows, merge, read, read_known};
use crate::state;
use crate::task::Task;

/// None deletes the row.
pub(crate) type Written = BTreeMap<Key, Option<Row>>;

#[derive(Clone)]
pub(crate) struct Changes<'a> {
    below: &'a dyn Rows,
    written: Written,
    /// By how much the rows of each grew and shrank since [`count_bytes`](Self::count_bytes).
    uncounted: BTreeMap<Place, Growth>,
    /// The number of the record.
    pub(crate) number: RecordNumber,
    pub(crate) now: Time,
    /// See [`Applied`].
    pub(crate) look_again: bool,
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
            number,
            now: clock.map_or(time, |clock| clock.max(time)),
            look_again: false,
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
                _ => {}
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
        let (was_ready, programs) = (head.is_ready(), head.programs());
        change(&mut head);
        self.count_users(head.boundary, programs, head.programs())?;
        let task = Key::Task(Task::Step(agent));
        if head.is_ready() {
            self.write(task, ())?;
        } else if was_ready {
            self.delete(&task)?;
        }
        self.write(Key::Agent(agent, Part::Head), head)
    }

    /// Deletes the rows with these keys, but at most so many, and says how many.
    pub(crate) fn delete_all(&mut self, keys: &Range<Key>, most: usize) -> io::Result<usize> {
        let rows = self.scan(&keys.start..&keys.end).take(most);
        let found: Vec<Key> = rows
            .map(|row| row.map(|(key, _)| key))
            .collect::<io::Result<_>>()?;
        for key in &found {
            self.delete(key)?;
        }
        Ok(found.len())
    }

    /// Brings the bytes of agents and boundaries up to date with the rows.
    pub(crate) fn count_bytes(&mut self) -> io::Result<()> {
        for (place, growth) in mem::take(&mut self.uncounted) {
            if growth.added == growth.removed {
                continue;
            }
            let boundary = match place {
                Place::Boundary(boundary) => boundary,
                Place::Agent(agent) => {
                    self.update(Key::Agent(agent, Part::Head), |agent: &mut Agent| {
                        agent.bytes = growth.on(agent.bytes);
                    })?;
                    state::agent(self, agent)?.boundary
                }
            };
            for (level, _) in state::levels(self, boundary)? {
                self.update(
                    Key::Boundary(level, Section::Head),
                    |boundary: &mut Boundary| {
                        boundary.bytes = growth.on(boundary.bytes);
                    },
                )?;
            }
        }
        Ok(())
    }

    fn change(&mut self, key: Key, row: Option<Row>) -> io::Result<()> {
        if let Some(place) = key.owner() {
            let before = self.get(&key)?.map_or(0, |row| key.bytes(&row));
            let growth = self.uncounted.entry(place).or_default();
            growth.added += row.as_ref().map_or(0, |row| key.bytes(row));
            growth.removed += before;
        }
        self.written.insert(key, row);
        Ok(())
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
