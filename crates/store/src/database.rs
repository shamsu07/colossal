//! The state's file: one [redb](https://www.redb.org) tree of rows, the last record they cover, and
//! a sum for each partition. redb never writes over a page that a commit needs, so after a crash the
//! file is as one of its commits left it.

use std::iter;
use std::mem;
use std::ops::Range;
use std::sync::Arc;

use colossal_core::{Key, RecordNumber, Row};
use redb::{
    Builder, Database, OwnedRange, ReadOnlyTable, ReadableDatabase, ReadableTable, Table,
    TableDefinition, WriteTransaction,
};
use twox_hash::XxHash3_64;

use crate::envelope::{decode_row, encode_row};
use crate::key;
use crate::layers::Changes;
use crate::partition::Partition;
use crate::{Error, Result};

type Bytes = &'static [u8];

pub(crate) type Found<'a> = Box<dyn Iterator<Item = Result<(Key, Row)>> + 'a>;

const ROWS: TableDefinition<Bytes, Bytes> = TableDefinition::new("rows");

/// In the order of [`Sums`].
const SUMS: TableDefinition<u8, u64> = TableDefinition::new("sums");

/// One row: the format of this file, the log's id and the last record.
const POSITION: TableDefinition<(), (u32, u128, u64)> = TableDefinition::new("position");

const FORMAT: u32 = 1;

/// Which record of which log a state is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Position {
    pub(crate) log: u128,
    pub(crate) record: RecordNumber,
}

/// For each partition the sum of its rows' hashes, by which two copies of the state at the same
/// record can be compared, and at last how many bytes all rows have with their keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sums([u64; Partition::COUNT + 1]);

impl Sums {
    pub(crate) const EMPTY: Self = Self([0; Partition::COUNT + 1]);

    pub(crate) fn bytes(&self) -> u64 {
        self.0[Partition::COUNT]
    }

    pub fn of(&self, partition: Partition) -> u64 {
        self.0[usize::from(partition.number())]
    }

    pub(crate) fn all(&self) -> &[u64] {
        &self.0
    }

    pub(crate) fn from_all(sums: &[u64]) -> Option<Self> {
        sums.try_into().ok().map(Self)
    }

    pub(crate) fn add(&mut self, key: &[u8], row: &[u8]) {
        let sum = &mut self.0[usize::from(key[0])];
        *sum = sum.wrapping_add(hash(key, row));
        self.0[Partition::COUNT] += length(key, row);
    }

    fn remove(&mut self, key: &[u8], row: &[u8]) {
        let sum = &mut self.0[usize::from(key[0])];
        *sum = sum.wrapping_sub(hash(key, row));
        self.0[Partition::COUNT] -= length(key, row);
    }
}

fn length(key: &[u8], row: &[u8]) -> u64 {
    (key.len() + row.len()) as u64
}

fn hash(key: &[u8], row: &[u8]) -> u64 {
    XxHash3_64::oneshot_with_seed(XxHash3_64::oneshot(key), row)
}

pub(crate) fn builder(cache: usize) -> Builder {
    let mut builder = Database::builder();
    builder.set_cache_size(cache);
    builder
}

/// The state as one commit left it, whatever is written after.
pub(crate) struct View {
    /// Its pages can be read for as long as the database is open.
    database: Arc<Database>,
    rows: ReadOnlyTable<Bytes, Bytes>,
    pub(crate) position: Position,
    pub(crate) sums: Sums,
}

impl View {
    pub(crate) fn new(database: Arc<Database>) -> Result<Self> {
        let transaction = database.begin_read()?;
        let position = transaction.open_table(POSITION)?.get_owned(())?;
        let (format, log, record) = position.ok_or(Error::Damaged("position"))?.value();
        if format != FORMAT {
            let number = u16::try_from(format).unwrap_or(u16::MAX);
            let what = "format of the state";
            return Err(Error::Unknown { what, number });
        }
        let mut sums = Vec::new();
        for sum in transaction.open_table(SUMS)?.iter()? {
            sums.push(sum?.1.value());
        }
        let record = RecordNumber(record);
        Ok(Self {
            rows: transaction.open_table(ROWS)?,
            position: Position { log, record },
            sums: Sums::from_all(&sums).ok_or(Error::Damaged("sums"))?,
            database,
        })
    }

    pub(crate) fn database(&self) -> &Arc<Database> {
        &self.database
    }

    pub(crate) fn get(&self, key: &Key) -> Result<Option<Row>> {
        let row = self.rows.get(&*key::encode(key))?;
        row.map(|row| decode_row(row.value())).transpose()
    }

    pub(crate) fn has(&self, key: &Key) -> Result<bool> {
        Ok(self.rows.get(&*key::encode(key))?.is_some())
    }

    /// The rows with these keys, which are of one address or tasks.
    pub(crate) fn scan(&self, keys: &Range<&Key>) -> Result<Found<'_>> {
        if !matches!(keys.start, Key::Task(_)) {
            return self.range(Partition::of_key(keys.start), keys);
        }
        // Every partition has its own tasks in order.
        let mut partitions = Vec::new();
        let mut next = Some(Partition::SHARED);
        while let Some(partition) = next {
            // An empty partition costs nothing, since the row behind it says where to go on.
            let first = key::encode_in(partition, keys.start);
            let Some(row) = self.rows.range(&*first..)?.next() else {
                break;
            };
            let found = Partition::of_bytes(row?.0.value())?;
            if found == partition {
                let mut rows = self.range(partition, keys)?;
                if let Some(first) = rows.next() {
                    partitions.push((first?, rows));
                }
                next = partition.next();
            } else {
                next = Some(found);
            }
        }
        Ok(Box::new(iter::from_fn(move || next_task(&mut partitions))))
    }

    fn range(&self, partition: Partition, keys: &Range<&Key>) -> Result<Found<'_>> {
        let first = key::encode_in(partition, keys.start);
        let end = key::encode_in(partition, keys.end);
        let rows = self.rows.range(&*first..&*end)?;
        Ok(Box::new(rows.map(|row| {
            let (key, row) = row?;
            Ok((key::decode(key.value())?, decode_row(row.value())?))
        })))
    }

    /// Reads every row. Fails if one can't be read, or if they aren't those that were written.
    pub(crate) fn check(&self) -> Result<()> {
        let mut sums = Sums::EMPTY;
        for row in self.all()? {
            let (key, row) = row?;
            key::decode(key.value())?;
            decode_row(row.value())?;
            sums.add(key.value(), row.value());
        }
        if sums == self.sums {
            Ok(())
        } else {
            Err(Error::Damaged("rows, whose sums differ"))
        }
    }

    pub(crate) fn all(&self) -> Result<OwnedRange<Bytes, Bytes>> {
        Ok(self.rows.range_owned(..)?)
    }
}

/// Takes the first of all tasks. Each partition comes with its own first one and those behind it.
fn next_task(partitions: &mut Vec<((Key, Row), Found<'_>)>) -> Option<Result<(Key, Row)>> {
    let firsts = partitions.iter().enumerate();
    let (place, _) = firsts.min_by(|(_, (a, _)), (_, (b, _))| a.0.cmp(&b.0))?;
    let (first, rows) = &mut partitions[place];
    match rows.next() {
        Some(Ok(next)) => Some(Ok(mem::replace(first, next))),
        Some(Err(error)) => Some(Err(error)),
        None => Some(Ok(partitions.swap_remove(place).0)),
    }
}

/// Writes changes to the rows, and with them what the state is of, in one commit.
pub(crate) fn write(database: &Database, changes: &Changes, position: Position) -> Result<()> {
    let mut transaction = database.begin_write()?;
    // Without this, opening the file after a crash reads all of it.
    transaction.set_quick_repair(true);
    let mut sums = read_sums(&transaction)?;
    let mut table = transaction.open_table(ROWS)?;
    let mut bytes = Vec::new();
    for (key, row) in &changes.rows {
        let key = key::encode(key);
        let before = if let Some(row) = row {
            bytes.clear();
            encode_row(row, &mut bytes);
            sums.add(&key, &bytes);
            table.insert(&*key, &*bytes)?
        } else {
            table.remove(&*key)?
        };
        if let Some(before) = before {
            sums.remove(&key, before.value());
        }
    }
    drop(table);
    finish(transaction, position, &sums)
}

fn read_sums(transaction: &WriteTransaction) -> Result<Sums> {
    let table = transaction.open_table(SUMS)?;
    let mut sums = Vec::new();
    for sum in table.iter()? {
        sums.push(sum?.1.value());
    }
    Sums::from_all(&sums).ok_or(Error::Damaged("sums"))
}

/// Adds rows to a file that is being made.
pub(crate) fn rows(transaction: &WriteTransaction) -> Result<Table<'_, Bytes, Bytes>> {
    Ok(transaction.open_table(ROWS)?)
}

/// Commits, and returns once that is durable.
pub(crate) fn finish(transaction: WriteTransaction, position: Position, sums: &Sums) -> Result<()> {
    let mut table = transaction.open_table(SUMS)?;
    for (number, sum) in (0..).zip(sums.0) {
        table.insert(number, sum)?;
    }
    drop(table);
    let position = (FORMAT, position.log, position.record.0);
    transaction.open_table(POSITION)?.insert((), position)?;
    Ok(transaction.commit()?)
}

#[cfg(test)]
mod tests {
    use colossal_core::Time;
    use redb::backends::InMemoryBackend;

    use super::*;

    #[test]
    fn the_sums_know_how_many_bytes_keys_and_rows_have() {
        let mut sums = Sums::EMPTY;
        sums.add(&[1, 2, 3], &[4; 10]);
        sums.add(&[1, 2], &[]);
        assert_eq!(sums.bytes(), 15);
        sums.remove(&[1, 2, 3], &[4; 10]);
        assert_eq!(sums.bytes(), 2);
    }

    #[test]
    fn a_row_that_the_sums_do_not_know_is_damage() {
        let key = key::encode(&Key::Clock);
        let mut row = Vec::new();
        encode_row(&Row::Time(Time(1)), &mut row);
        let mut sums = Sums::EMPTY;
        sums.add(&key, &row);
        for (sums, is_right) in [(sums, true), (Sums::EMPTY, false)] {
            let backend = InMemoryBackend::new();
            let database = builder(1 << 20).create_with_backend(backend).unwrap();
            let transaction = database.begin_write().unwrap();
            rows(&transaction).unwrap().insert(&*key, &*row).unwrap();
            let position = Position {
                log: 7,
                record: RecordNumber(1),
            };
            finish(transaction, position, &sums).unwrap();
            let view = View::new(Arc::new(database)).unwrap();
            assert_eq!(view.check().is_ok(), is_right);
        }
    }
}
