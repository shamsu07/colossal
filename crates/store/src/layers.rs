//! The state as the core sees it: what changed lately, over what a checkpoint is writing, over what
//! is on disk.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::iter;
use std::ops::Range;
use std::sync::Arc;

use colossal_core::{Key, Row, Rows, WaitOn, merge};

use crate::Result;
use crate::database::View;
use crate::partition::Partition;

type Scan<'a> = Box<dyn Iterator<Item = io::Result<(Key, Row)>> + 'a>;

/// Rows that changed. None is one that was deleted.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    pub(crate) rows: BTreeMap<Key, Option<Row>>,
    /// About what they take up in memory.
    pub(crate) bytes: usize,
}

impl Changes {
    fn set(&mut self, key: Key, row: Option<Row>) {
        self.bytes += size(&key, row.as_ref());
        let names = size(&key, None);
        if let Some(before) = self.rows.insert(key, row) {
            self.bytes -= names + before.as_ref().map_or(0, texts);
        }
    }

    fn forget(&mut self, key: &Key) {
        if let Some(before) = self.rows.remove(key) {
            self.bytes -= size(key, before.as_ref());
        }
    }

    fn scan(&self, keys: Range<&Key>) -> impl Iterator<Item = (Key, Option<Row>)> + use<'_> {
        let rows = self.rows.range::<Key, _>(keys);
        rows.map(|(key, row)| (key.clone(), row.clone()))
    }
}

fn size(key: &Key, row: Option<&Row>) -> usize {
    /// A tree of such pairs is two thirds full.
    const PAIR: usize = size_of::<(Key, Option<Row>)>() * 3 / 2;
    let names = match key {
        Key::Agent(_, part) => usize::try_from(part.bytes()).unwrap_or(usize::MAX),
        Key::Clock | Key::Boundary(_) | Key::Request(..) | Key::Address(_) | Key::Task(_) => 0,
    };
    PAIR + names + row.map_or(0, texts)
}

/// What a row holds apart from its fields of fixed size.
fn texts(row: &Row) -> usize {
    let bytes = match row {
        // It counts the room for its answer, which isn't there yet.
        Row::Wait(wait) => match &wait.on {
            WaitOn::Person(question) => return question.len(),
            WaitOn::Call | WaitOn::Message | WaitOn::Timer => 0,
        },
        other => other.bytes(),
    };
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

pub(crate) struct Layers {
    pub(crate) recent: Changes,
    /// What the checkpoint under way writes.
    pub(crate) writing: Option<Arc<Changes>>,
    pub(crate) saved: View,
    /// No task has a key in this range. Tasks are done from the front, and each leaves a deletion
    /// there until the next checkpoint, which no scan should go over twice.
    done: RefCell<Range<Key>>,
}

impl Layers {
    pub(crate) fn new(saved: View) -> Self {
        Self {
            recent: Changes::default(),
            writing: None,
            saved,
            done: RefCell::new(Key::Clock..Key::Clock),
        }
    }

    fn is_below(&self, key: &Key) -> Result<bool> {
        let writing = self.writing.as_ref();
        match writing.and_then(|writing| writing.rows.get(key)) {
            Some(row) => Ok(row.is_some()),
            None => self.saved.has(key),
        }
    }

    fn merge<'a>(
        &'a self,
        saved: impl Iterator<Item = Result<(Key, Row)>> + 'a,
        keys: Range<&Key>,
    ) -> Scan<'a> {
        let saved = saved.map(|row| row.map_err(io::Error::from));
        let recent = self.recent.scan(keys.clone());
        match &self.writing {
            Some(writing) => Box::new(merge(merge(saved, writing.scan(keys)), recent)),
            None => Box::new(merge(saved, recent)),
        }
    }

    /// The tasks of all partitions in one order.
    fn scan_tasks(&self, keys: &Range<&Key>) -> Result<Scan<'_>> {
        let mut done = self.done.borrow_mut();
        let is_known = done.contains(keys.start);
        let start = if is_known { &done.end } else { keys.start }.clone();
        if start >= *keys.end {
            return Ok(Box::new(iter::empty()));
        }
        let mut partitions = Vec::new();
        for partition in Partition::all() {
            let mut rows = self.saved.range(partition, &(&start..keys.end))?;
            if let Some(first) = rows.next() {
                partitions.push((first?, rows));
            }
        }
        let saved = iter::from_fn(move || {
            let firsts = partitions.iter().enumerate();
            let (first, _) = firsts.min_by(|(_, (a, _)), (_, (b, _))| a.0.cmp(&b.0))?;
            match partitions[first].1.next() {
                Some(Ok(next)) => {
                    let row = std::mem::replace(&mut partitions[first].0, next);
                    Some(Ok(row))
                }
                Some(Err(error)) => Some(Err(error)),
                None => Some(Ok(partitions.swap_remove(first).0)),
            }
        });
        let mut rows = self.merge(saved, &start..keys.end).peekable();
        let first = match rows.peek() {
            Some(Ok((key, _))) => key,
            Some(Err(_)) => return Ok(Box::new(rows)),
            None => keys.end,
        };
        if !is_known {
            done.start = keys.start.clone();
        }
        done.end = first.clone();
        Ok(Box::new(rows))
    }
}

impl Rows for Layers {
    fn get(&self, key: &Key) -> io::Result<Option<Row>> {
        let recent = self.recent.rows.get(key);
        let writing = self.writing.as_ref();
        match recent.or_else(|| writing.and_then(|writing| writing.rows.get(key))) {
            Some(row) => Ok(row.clone()),
            None => Ok(self.saved.get(key)?),
        }
    }

    fn scan(&self, keys: Range<&Key>) -> Scan<'_> {
        let rows = if matches!(keys.start, Key::Task(_)) {
            self.scan_tasks(&keys)
        } else {
            let saved = self.saved.range(Partition::of_key(keys.start), &keys);
            saved.map(|saved| self.merge(saved, keys))
        };
        rows.unwrap_or_else(|error| Box::new(iter::once(Err(error.into()))))
    }

    fn put(&mut self, key: Key, row: Row) -> io::Result<()> {
        let done = self.done.get_mut();
        if done.contains(&key) {
            done.end = key.clone();
        }
        self.recent.set(key, Some(row));
        Ok(())
    }

    /// A row that was made since the last checkpoint goes without a trace.
    fn delete(&mut self, key: &Key) -> io::Result<()> {
        if self.recent.rows.contains_key(key) && !self.is_below(key)? {
            self.recent.forget(key);
        } else {
            self.recent.set(key.clone(), None);
        }
        Ok(())
    }
}
