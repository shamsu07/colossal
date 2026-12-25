//! The state's file: one [redb](https://www.redb.org) tree of rows, the last record they cover, and
//! a sum for each partition. redb never writes over a page that a commit needs, so after a crash the
//! file is as one of its commits left it.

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

const ROWS: TableDefinition<Bytes, Bytes> = TableDefinition::new("rows");

/// By partition.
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
/// record can be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sums([u64; Partition::COUNT]);

impl Sums {
    pub(crate) const EMPTY: Self = Self([0; Partition::COUNT]);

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
    }

    fn remove(&mut self, key: &[u8], row: &[u8]) {
        let sum = &mut self.0[usize::from(key[0])];
        *sum = sum.wrapping_sub(hash(key, row));
    }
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

    /// The rows of one partition with these keys.
    pub(crate) fn range(
        &self,
        partition: Partition,
        keys: &Range<&Key>,
    ) -> Result<impl Iterator<Item = Result<(Key, Row)>> + use<'_>> {
        let bytes = |key| {
            let mut bytes = Vec::with_capacity(64);
            key::encode_in(partition, key, &mut bytes);
            bytes
        };
        let keys = bytes(keys.start)..bytes(keys.end);
        let rows = self.rows.range(&*keys.start..&*keys.end)?;
        Ok(rows.map(|row| {
            let (key, row) = row?;
            Ok((key::decode(key.value())?, decode_row(row.value())?))
        }))
    }

    pub(crate) fn all(&self) -> Result<OwnedRange<Bytes, Bytes>> {
        Ok(self.rows.range_owned(..)?)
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
    for partition in Partition::all() {
        table.insert(partition.number(), sums.of(partition))?;
    }
    drop(table);
    let position = (FORMAT, position.log, position.record.0);
    transaction.open_table(POSITION)?.insert((), position)?;
    Ok(transaction.commit()?)
}
