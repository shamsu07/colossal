//! What would come of a change: the core's own answer, on rows that are thrown away.

use std::collections::BTreeMap;
use std::io;
use std::ops::Range;

use colossal_core::{
    Entry, Error, Key, Record, RecordNumber, Refusal, Row, Rows, Time, apply, merge,
};
use colossal_node::Submission;

/// Rows with changes on top that nobody else sees.
struct Draft<'a> {
    rows: &'a dyn Rows,
    changes: BTreeMap<Key, Option<Row>>,
}

/// Above all that a log will ever have, and below what the ids of boundaries have room for.
const NUMBER: RecordNumber = RecordNumber(1 << 50);

pub(crate) fn refusal(
    rows: &dyn Rows,
    submission: Submission,
    now: Time,
) -> io::Result<Option<Refusal>> {
    let mut draft = Draft {
        rows,
        changes: BTreeMap::new(),
    };
    let Submission { request, command } = submission;
    let entry = Entry {
        number: NUMBER,
        time: now,
        record: Record::Outside { request, command },
    };
    match apply(&mut draft, entry) {
        Ok(_) => Ok(None),
        Err(Error::Refused(refusal)) => Ok(Some(refusal)),
        Err(Error::Rows(error)) => Err(error),
    }
}

impl Rows for Draft<'_> {
    fn get(&self, key: &Key) -> io::Result<Option<Row>> {
        match self.changes.get(key) {
            Some(change) => Ok(change.clone()),
            None => self.rows.get(key),
        }
    }

    fn scan(&self, keys: Range<&Key>) -> Box<dyn Iterator<Item = io::Result<(Key, Row)>> + '_> {
        let changes = self.changes.range(keys.start..keys.end);
        let changes = changes.map(|(key, change)| (key.clone(), change.clone()));
        Box::new(merge(self.rows.scan(keys), changes))
    }

    fn put(&mut self, key: Key, row: Row) -> io::Result<()> {
        self.changes.insert(key, Some(row));
        Ok(())
    }

    fn delete(&mut self, key: &Key) -> io::Result<()> {
        self.changes.insert(key.clone(), None);
        Ok(())
    }
}
