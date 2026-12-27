//! The state as the core sees it: what changed lately, over what a checkpoint is writing, over what
//! is on disk.

use std::cell::RefCell;
use std::collections::{BTreeMap, btree_map};
use std::io;
use std::iter;
use std::ops::Range;
use std::sync::Arc;

use colossal_core::{Agent, Boundary, Key, Row, Rows, Section, merge};

use crate::Result;
use crate::database::{Found, View};
use crate::gaps::Gaps;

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
    gaps: RefCell<Gaps>,
}

impl Layers {
    pub(crate) fn new(saved: View) -> Self {
        Self {
            near: RefCell::default(),
            recent: Changes::default(),
            writing: None,
            saved,
            gaps: RefCell::default(),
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

    fn find(&self, keys: &Range<&Key>) -> Result<Scan<'_>> {
        /// It takes about as long to step over so many rows as to note that they are gone.
        const MANY: usize = 32;
        let skipped = self.gaps.borrow().end(keys.start).cloned();
        let rest = skipped.as_ref().unwrap_or(keys.start)..keys.end;
        if rest.start >= rest.end {
            return Ok(Box::new(iter::empty()));
        }
        let saved = self.saved.scan(&rest)?;
        let recent = self.recent.rows.range::<Key, _>(rest.clone());
        let deleted = recent.clone().take_while(|(_, row)| row.is_none());
        let steps_over_many = deleted.take(MANY).count() == MANY;
        let rows = self.merge(saved, rest.clone(), recent);
        if !steps_over_many {
            return Ok(rows);
        }
        let mut rows = rows.peekable();
        let first = match rows.peek() {
            Some(Ok((key, _))) => key,
            Some(Err(_)) => return Ok(Box::new(rows)),
            None => rest.end,
        };
        if rest.start < first {
            self.gaps.borrow_mut().add(keys.start, first);
        }
        Ok(Box::new(rows))
    }

    fn merge<'a>(
        &'a self,
        saved: Found<'a>,
        keys: Range<&Key>,
        recent: btree_map::Range<'a, Key, Option<Row>>,
    ) -> Scan<'a> {
        let saved = saved.map(|row| row.map_err(io::Error::from));
        let recent = recent.map(|(key, row)| (key.clone(), row.clone()));
        match &self.writing {
            Some(writing) => Box::new(merge(merge(saved, writing.scan(keys)), recent)),
            None => Box::new(merge(saved, recent)),
        }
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
        self.find(&keys)
            .unwrap_or_else(|error| Box::new(iter::once(Err(error.into()))))
    }

    fn put(&mut self, key: Key, row: Row) -> io::Result<()> {
        self.gaps.get_mut().fill(&key);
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
    use colossal_core::testing::Dice;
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

    fn number(number: u64) -> Key {
        Key::Boundary(BoundaryId(1), Section::Person(RecordNumber(number)))
    }

    /// As if a checkpoint had taken all that changed, but isn't through.
    fn save(layers: &mut Layers) {
        layers.writing = Some(Arc::new(std::mem::take(&mut layers.recent)));
    }

    #[test]
    fn working_through_rows_does_not_step_over_all_that_are_done() {
        let mut layers = empty();
        for row in 0..1_000 {
            layers.put(number(row), Time(row).into()).unwrap();
        }
        save(&mut layers);
        let (first, end) = (number(0), number(u64::MAX));
        for row in 0..1_000 {
            let (next, _) = layers.scan(&first..&end).next().unwrap().unwrap();
            assert_eq!(next, number(row));
            let begins = layers.gaps.borrow().end(&first).cloned();
            let begins = begins.unwrap_or(first.clone());
            let done = layers.recent.rows.range(begins..next.clone()).count();
            assert!(done <= 32, "steps over {done}");
            layers.delete(&next).unwrap();
        }
        assert!(layers.scan(&first..&end).next().is_none());
    }

    #[test]
    fn rows_are_found_wherever_others_were_deleted() {
        const ROWS: u64 = 1_000;
        let mut dice = Dice(1);
        let mut layers = empty();
        let mut right = BTreeMap::new();
        for row in 0..ROWS {
            layers.put(number(row), Time(row).into()).unwrap();
            right.insert(number(row), Row::from(Time(row)));
        }
        save(&mut layers);
        for _ in 0..1_000 {
            let first = dice.roll(ROWS);
            // Many side by side go at once, and a few come again.
            if dice.roll(2) == 0 {
                for row in first..first + dice.roll(200) {
                    layers.delete(&number(row)).unwrap();
                    right.remove(&number(row));
                }
            } else {
                layers.put(number(first), Time(first).into()).unwrap();
                right.insert(number(first), Row::from(Time(first)));
            }
            for _ in 0..10 {
                let start = number(dice.roll(ROWS));
                let end = number(ROWS + dice.roll(100));
                let found: Vec<_> = layers.scan(&start..&end).map(Result::unwrap).collect();
                let rows = right.range(start..end);
                let rows: Vec<_> = rows.map(|(key, row)| (key.clone(), row.clone())).collect();
                assert_eq!(found, rows);
            }
        }
    }
}
