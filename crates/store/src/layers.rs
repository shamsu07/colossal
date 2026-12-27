//! The state as the core sees it: what changed lately, over what a checkpoint is writing, over what
//! is on disk.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::iter;
use std::ops::Range;
use std::sync::Arc;

use colossal_core::{Agent, Boundary, Key, Row, Rows, Section, merge};

use crate::Result;
use crate::database::{Found, View};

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
        Key::Boundary(
            _,
            Section::Program(name)
            | Section::Tool(name)
            | Section::Handed(name)
            | Section::Boundary(name)
            | Section::ToolKey(name),
        ) => name.0.len(),
        Key::Clock
        | Key::HashKey
        | Key::Boundary(..)
        | Key::Request(..)
        | Key::Address(_)
        | Key::Task(_) => 0,
    };
    PAIR + names + row.map_or(0, texts)
}

/// What a row holds outside of itself.
fn texts(row: &Row) -> usize {
    let bytes = match row {
        // It counts the room for its answer, which isn't there yet.
        Row::Wait(wait) => return wait.tag.0.len(),
        Row::Agent(head) => return size_of::<Agent>() + head.name.0.len(),
        Row::Boundary(head) => return size_of::<Boundary>() + head.name.0.len(),
        other => other.bytes(),
    };
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

pub(crate) struct Layers {
    /// Rows of all layers that were read lately. A transition reads the same few again and again,
    /// and all of them the same boundaries.
    near: RefCell<Changes>,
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
            near: RefCell::default(),
            recent: Changes::default(),
            writing: None,
            saved,
            done: RefCell::new(Key::Clock..Key::Clock),
        }
    }

    /// Takes a changed row, or a deletion.
    fn change(&mut self, key: Key, row: Option<Row>) {
        let near = self.near.get_mut();
        if near.rows.contains_key(&key) {
            near.set(key.clone(), row.clone());
        }
        self.recent.set(key, row);
    }

    fn look_up(&self, key: &Key) -> Result<Option<Row>> {
        let recent = self.recent.rows.get(key);
        let writing = self.writing.as_ref();
        match recent.or_else(|| writing.and_then(|writing| writing.rows.get(key))) {
            Some(row) => Ok(row.clone()),
            None => self.saved.get(key),
        }
    }

    fn is_below(&self, key: &Key) -> Result<bool> {
        let writing = self.writing.as_ref();
        match writing.and_then(|writing| writing.rows.get(key)) {
            Some(row) => Ok(row.is_some()),
            None => self.saved.has(key),
        }
    }

    fn merge<'a>(&'a self, saved: Found<'a>, keys: Range<&Key>) -> Scan<'a> {
        let saved = saved.map(|row| row.map_err(io::Error::from));
        let recent = self.recent.scan(keys.clone());
        match &self.writing {
            Some(writing) => Box::new(merge(merge(saved, writing.scan(keys)), recent)),
            None => Box::new(merge(saved, recent)),
        }
    }

    /// Goes over what is done only once.
    fn scan_tasks(&self, keys: &Range<&Key>) -> Result<Scan<'_>> {
        let mut done = self.done.borrow_mut();
        let is_known = done.contains(keys.start);
        let start = if is_known { &done.end } else { keys.start }.clone();
        if start >= *keys.end {
            return Ok(Box::new(iter::empty()));
        }
        let keys = &start..keys.end;
        let mut rows = self.merge(self.saved.scan(&keys)?, keys.clone()).peekable();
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
        /// A few times what one transition reads.
        const NEAR: usize = 64 << 10;
        let mut near = self.near.borrow_mut();
        if let Some(row) = near.rows.get(key) {
            return Ok(row.clone());
        }
        let row = self.look_up(key)?;
        if near.bytes > NEAR {
            *near = Changes::default();
        }
        near.set(key.clone(), row.clone());
        Ok(row)
    }

    fn scan(&self, keys: Range<&Key>) -> Scan<'_> {
        let rows = if matches!(keys.start, Key::Task(_)) {
            self.scan_tasks(&keys)
        } else {
            let saved = self.saved.scan(&keys);
            saved.map(|saved| self.merge(saved, keys))
        };
        rows.unwrap_or_else(|error| Box::new(iter::once(Err(error.into()))))
    }

    fn put(&mut self, key: Key, row: Row) -> io::Result<()> {
        let done = self.done.get_mut();
        if done.contains(&key) {
            done.end = key.clone();
        }
        self.change(key, Some(row));
        Ok(())
    }

    /// A row that was made since the last checkpoint goes without a trace.
    fn delete(&mut self, key: &Key) -> io::Result<()> {
        if self.recent.rows.contains_key(key) && !self.is_below(key)? {
            self.recent.forget(key);
            self.near.get_mut().forget(key);
        } else {
            self.change(key.clone(), None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use colossal_core::{BoundaryId, RecordNumber, Section, Time};
    use redb::backends::InMemoryBackend;

    use super::*;
    use crate::database::{self, Position, Sums, builder};

    fn empty() -> Layers {
        let backend = InMemoryBackend::new();
        let database = builder(1 << 20).create_with_backend(backend).unwrap();
        let transaction = database.begin_write().unwrap();
        drop(database::rows(&transaction).unwrap());
        let position = Position {
            log: 7,
            record: RecordNumber(0),
        };
        database::finish(transaction, position, &Sums::EMPTY).unwrap();
        Layers::new(View::new(Arc::new(database)).unwrap())
    }

    #[test]
    fn a_row_that_went_before_a_checkpoint_never_gets_to_the_disk() {
        let mut layers = empty();
        let key = Key::Boundary(BoundaryId(1), Section::Head);
        layers.put(key.clone(), Time(1).into()).unwrap();
        layers.delete(&key).unwrap();
        assert!(layers.recent.rows.is_empty());
        assert_eq!(layers.recent.bytes, 0);
        assert_eq!(layers.get(&key).unwrap(), None);

        layers.put(key.clone(), Time(1).into()).unwrap();
        layers.writing = Some(Arc::new(std::mem::take(&mut layers.recent)));
        layers.delete(&key).unwrap();
        assert_eq!(
            layers.recent.rows.get(&key),
            Some(&None),
            "it is on disk soon"
        );
        assert_eq!(layers.get(&key).unwrap(), None);
    }
}
