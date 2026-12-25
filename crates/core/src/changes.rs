//! What a record is about to change.
//!
//! A transition writes here, and nothing reaches the rows before the whole record is accepted. So a
//! refused record changes nothing, whatever it had done by then. Everything is counted here too:
//! an agent's bytes follow from its rows, and its row among the tasks from its head.

use std::collections::BTreeMap;
use std::io;
use std::mem;

use crate::agent::Agent;
use crate::boundary::Boundary;
use crate::ids::{AgentRef, RecordNumber, Time};
use crate::rows::{Key, Part, Row, Rows, merge, read, read_known};
use crate::state;
use crate::task::Task;

/// None deletes the row.
pub(crate) type Written = BTreeMap<Key, Option<Row>>;

#[derive(Clone)]
pub(crate) struct Changes<'a> {
    below: &'a dyn Rows,
    written: Written,
    /// By how much agents grew and shrank since [`count_bytes`](Self::count_bytes).
    uncounted: BTreeMap<AgentRef, Growth>,
    /// The number of the record.
    pub(crate) number: RecordNumber,
    pub(crate) now: Time,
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
        };
        if clock != Some(changes.now) {
            changes.write(Key::Clock, changes.now)?;
        }
        Ok(changes)
    }

    /// What to write, and which tasks are among it.
    pub(crate) fn finish(mut self) -> io::Result<(Written, Vec<Task>)> {
        self.count_bytes()?;
        let tasks = self.written.iter().filter_map(|(key, row)| {
            if let Key::Task(task) = key
                && row.is_some()
            {
                Some(task.clone())
            } else {
                None
            }
        });
        let tasks = tasks.collect();
        Ok((self.written, tasks))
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

    /// Changes the head of an agent, and with it whether the agent is among the tasks. Don't change
    /// one that was read before another transition ran.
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

    /// Deletes an agent's rows from `first` on for as long as they belong, but at most so many, and
    /// says how many.
    pub(crate) fn delete_parts(
        &mut self,
        agent: AgentRef,
        first: Part,
        most: usize,
        belongs: impl Fn(&Part) -> bool,
    ) -> io::Result<usize> {
        let mut keys = Vec::new();
        for row in self.scan(&Key::Agent(agent, first)).take(most) {
            let (key, _) = row?;
            let is_part =
                matches!(&key, Key::Agent(owner, part) if *owner == agent && belongs(part));
            if !is_part {
                break;
            }
            keys.push(key);
        }
        for key in &keys {
            self.delete(key)?;
        }
        Ok(keys.len())
    }

    /// Brings the bytes of agents and boundaries up to date with the rows.
    pub(crate) fn count_bytes(&mut self) -> io::Result<()> {
        for (agent, growth) in mem::take(&mut self.uncounted) {
            if growth.added == growth.removed {
                continue;
            }
            let boundary = state::agent(self, agent)?.boundary;
            self.update(Key::Agent(agent, Part::Head), |agent: &mut Agent| {
                agent.bytes = growth.on(agent.bytes);
            })?;
            for (level, _) in state::levels(self, boundary)? {
                self.update(Key::Boundary(level), |boundary: &mut Boundary| {
                    boundary.bytes = growth.on(boundary.bytes);
                })?;
            }
        }
        Ok(())
    }

    fn change(&mut self, key: Key, row: Option<Row>) -> io::Result<()> {
        if let Key::Agent(agent, part) = &key {
            let bytes = |row: &Row| match row.bytes() {
                0 => 0,
                content => part.bytes() + content,
            };
            let before = self.get(&key)?.as_ref().map_or(0, bytes);
            let growth = self.uncounted.entry(*agent).or_default();
            growth.added += row.as_ref().map_or(0, bytes);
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

    fn scan(&self, from: &Key) -> Box<dyn Iterator<Item = io::Result<(Key, Row)>> + '_> {
        let written = self.written.range(from..);
        let written = written.map(|(key, row)| (key.clone(), row.clone()));
        Box::new(merge(self.below.scan(from), written))
    }

    fn put(&mut self, key: Key, row: Row) -> io::Result<()> {
        self.change(key, Some(row))
    }

    fn delete(&mut self, key: &Key) -> io::Result<()> {
        self.change(key.clone(), None)
    }
}
