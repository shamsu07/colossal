//! Copies of the state for a node that lacks records which the log no longer has.
//!
//! A copy is all rows of one checkpoint in the order of their bytes, in numbered pieces, and at last
//! the sums. The receiver writes them to a file of its own. That file gets the name of a whole copy
//! when it is on disk and its sums agree, and takes the state's place when the log on disk starts
//! after its record. So a crash at any point leaves the old state with the old log or the new state
//! with the new one.

use std::fmt;
use std::sync::Arc;

use colossal_core::RecordNumber;
use redb::{Database, OwnedRange, WriteTransaction};
use serde::{Deserialize, Serialize};
use serde_bytes::Bytes;

use crate::database::{self, Position, Sums, View, builder};
use crate::disk::{Disk, Name};
use crate::envelope::{self, Kind, decode_row, unwrap, wrap};
use crate::store::Memory;
use crate::{Error, Result, key};

/// A piece is full at this size. The row that fills it may be some megabytes longer.
const PIECE: usize = 256 << 10;

/// What a piece begins with.
#[derive(Serialize, Deserialize)]
struct Head {
    /// The record that the copy is of.
    record: RecordNumber,
    /// The piece's place, from 0.
    place: u64,
    /// In the last piece, which has no rows.
    sums: Option<Vec<u64>>,
}

/// The pieces of a copy, in order. Later checkpoints don't change them, but until this is dropped
/// the file can't use the room of rows that they replace.
pub struct Outgoing {
    rows: OwnedRange<&'static [u8], &'static [u8]>,
    /// None once the last piece is out.
    view: Option<View>,
    record: RecordNumber,
    place: u64,
}

impl Outgoing {
    pub(crate) fn new(view: View) -> Result<Self> {
        Ok(Self {
            rows: view.all()?,
            record: view.position.record,
            view: Some(view),
            place: 0,
        })
    }

    /// The record that the copy is of.
    pub fn record(&self) -> RecordNumber {
        self.record
    }

    fn piece(&mut self, view: View) -> Result<Vec<u8>> {
        let mut rows = Vec::with_capacity(PIECE);
        while rows.len() < PIECE
            && let Some(row) = self.rows.next()
        {
            let (key, row) = row?;
            let row = (Bytes::new(key.value()), Bytes::new(row.value()));
            envelope::put(&row, &mut rows);
        }
        let head = Head {
            record: self.record,
            place: self.place,
            sums: rows.is_empty().then(|| view.sums.all().to_vec()),
        };
        if !rows.is_empty() {
            self.view = Some(view);
        }
        self.place += 1;
        let mut piece = Vec::with_capacity(rows.len() + 32);
        wrap(Kind::Piece, &mut piece, |out| {
            envelope::put(&head, out);
            out.extend(rows);
        });
        Ok(piece)
    }
}

impl Iterator for Outgoing {
    type Item = Result<Vec<u8>>;

    fn next(&mut self) -> Option<Self::Item> {
        let view = self.view.take()?;
        Some(self.piece(view))
    }
}

/// A copy that isn't all here. Its file goes when this is dropped, or else at the next start.
pub struct Incoming {
    // These two are closed before their file goes.
    transaction: WriteTransaction,
    database: Database,
    file: Unplaced,
    log: u128,
    /// The record that the copy is of, once a piece said so.
    record: Option<RecordNumber>,
    place: u64,
    last_key: Vec<u8>,
    sums: Sums,
}

#[derive(Debug)]
pub enum Received {
    /// More has to come.
    Part(Box<Incoming>),
    Whole(Whole),
}

impl Incoming {
    pub(crate) fn new(disk: Arc<dyn Disk>, log: u128, memory: Memory) -> Result<Self> {
        disk.remove(Name::Half)?;
        let file = Unplaced {
            disk,
            name: Some(Name::Half),
        };
        let database = file.disk.open(Name::Half, &builder(memory.cache))?;
        let transaction = database.begin_write()?;
        drop(database::rows(&transaction)?);
        Ok(Self {
            transaction,
            database,
            file,
            log,
            record: None,
            place: 0,
            last_key: Vec::new(),
            sums: Sums::EMPTY,
        })
    }

    /// Takes in the next piece. The last one returns when the whole copy is durable, which takes as
    /// long as writing it. After an error the copy is gone, and another one has to begin.
    pub fn take(mut self, piece: &[u8]) -> Result<Received> {
        const DAMAGED: Error = Error::Damaged("piece");
        let content = unwrap(Kind::Piece, piece)?;
        let (head, rows): (Head, _) = postcard::take_from_bytes(content).map_err(|_| DAMAGED)?;
        let record = *self.record.get_or_insert(head.record);
        if head.record != record || head.place != self.place {
            return Err(Error::Damaged("order of pieces"));
        }
        self.place += 1;
        let Some(sums) = head.sums else {
            self.add_rows(rows)?;
            return Ok(Received::Part(Box::new(self)));
        };
        if !rows.is_empty() {
            return Err(DAMAGED);
        }
        if Sums::from_all(&sums) != Some(self.sums) {
            return Err(Error::Damaged("copy, whose sums differ"));
        }
        self.finish(record).map(Received::Whole)
    }

    fn add_rows(&mut self, mut rows: &[u8]) -> Result<()> {
        let mut table = database::rows(&self.transaction)?;
        while !rows.is_empty() {
            let row = postcard::take_from_bytes::<(&Bytes, &Bytes)>(rows);
            let ((key, row), rest) = row.map_err(|_| Error::Damaged("piece"))?;
            rows = rest;
            if **key <= *self.last_key {
                return Err(Error::Damaged("order of rows"));
            }
            // What can't be read must not get in.
            key::decode(key)?;
            decode_row(row)?;
            self.sums.add(key, row);
            table.insert(&**key, &**row)?;
            self.last_key.clear();
            self.last_key.extend_from_slice(key);
        }
        Ok(())
    }

    fn finish(self, record: RecordNumber) -> Result<Whole> {
        let position = Position {
            log: self.log,
            record,
        };
        database::finish(self.transaction, position, &self.sums)?;
        self.database.close()?;
        let mut file = self.file;
        file.rename(Name::Whole)?;
        Ok(Whole { file, record })
    }
}

/// A copy that is all here and durable, but not yet the state. It goes when this is dropped, or at
/// the next start if the log doesn't say that it starts after its record.
#[derive(Debug)]
pub struct Whole {
    file: Unplaced,
    record: RecordNumber,
}

impl Whole {
    /// The record that the copy is of.
    pub fn record(&self) -> RecordNumber {
        self.record
    }

    pub(crate) fn publish(mut self, name: Name) -> Result<()> {
        self.file.rename(name)?;
        self.file.name = None;
        Ok(())
    }
}

/// A file that goes when it is dropped before it has found its place.
#[derive(Debug)]
struct Unplaced {
    disk: Arc<dyn Disk>,
    name: Option<Name>,
}

impl Unplaced {
    fn rename(&mut self, to: Name) -> Result<()> {
        if let Some(from) = self.name.replace(to) {
            self.disk.rename(from, to)?;
        }
        Ok(self.disk.sync()?)
    }
}

impl Drop for Unplaced {
    fn drop(&mut self) {
        if let Some(name) = self.name {
            // The next start tries again.
            let _ = self.disk.remove(name);
        }
    }
}

impl fmt::Debug for Outgoing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Outgoing")
            .field("record", &self.record)
            .field("place", &self.place)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Incoming {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Incoming")
            .field("record", &self.record)
            .field("place", &self.place)
            .finish_non_exhaustive()
    }
}
