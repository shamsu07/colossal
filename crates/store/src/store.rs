//! Opening the state, applying records to it, and writing checkpoints of it.

use std::fmt;
use std::io;
use std::panic::catch_unwind;
use std::path::Path;
use std::sync::Arc;

use colossal_core::{Applied, Entry, RecordNumber, Rows};
use redb::Database;

use crate::copy::{Incoming, Outgoing, Whole};
use crate::database::{self, Position, Sums, View, builder};
use crate::disk::{Directory, Disk, Name};
use crate::layers::{Changes, Layers};
use crate::unchanged::Unchanged;
use crate::{Error, Result};

/// The log that a state follows, and which records it still holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Log {
    pub id: u128,
    /// The last record that was trimmed, which the state has to cover. 0 if none was.
    pub trimmed: RecordNumber,
    /// The last record on disk. 0 if there is none.
    pub last: RecordNumber,
}

/// How many bytes the state may take up in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    /// For what changed since the last checkpoint, and in the one under way.
    pub changes: usize,
    /// For pages of the file, and as much again while a copy comes in.
    pub cache: usize,
}

/// How much of [`Memory::changes`] is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Room {
    Enough,
    /// Half is used up, so it is time for a checkpoint.
    Low,
    /// The other half is used up too. Apply nothing until the checkpoint under way is finished.
    None,
}

pub struct Store {
    disk: Arc<dyn Disk>,
    memory: Memory,
    layers: Layers,
    applied: RecordNumber,
    /// Set when a record may be applied in part. No checkpoint may be taken of that.
    has_failed: bool,
}

impl Store {
    /// Opens the state in this directory, or makes an empty one for a log that has all its records.
    /// The log has to be on disk already, since a state without its log is refused.
    pub fn open(directory: &Path, log: Log, memory: Memory) -> Result<Self> {
        Self::open_on(Arc::new(Directory(directory.to_owned())), log, memory)
    }

    pub(crate) fn open_on(disk: Arc<dyn Disk>, log: Log, memory: Memory) -> Result<Self> {
        let database = open_database(&*disk, log, memory)?;
        Self::over(disk, database, log, memory)
    }

    /// Opens the state for reading, once all of it was checked. Nothing in the directory changes, and
    /// what is done to the state from then on stays in memory.
    pub fn open_checked(directory: &Path, log: Log, memory: Memory) -> Result<Self> {
        let open = || {
            let disk = Arc::new(Unchanged::new(&Directory(directory.to_owned()))?);
            let mut database = open_database(&*disk, log, memory)?;
            if !database.check_integrity()? {
                return Err(Error::Damaged("state"));
            }
            let store = Self::over(disk, database, log, memory)?;
            store.layers.saved.check()?;
            Ok(store)
        };
        // redb trusts what it once wrote, and panics over some of what else can be there.
        catch_unwind(open).unwrap_or(Err(Error::Damaged("state, which redb can't read")))
    }

    fn over(disk: Arc<dyn Disk>, database: Database, log: Log, memory: Memory) -> Result<Self> {
        let view = View::new(Arc::new(database))?;
        let Position { log: id, record } = view.position;
        if id != log.id || record < log.trimmed || record > log.last {
            return Err(Error::WrongLog { state: record });
        }
        Ok(Self {
            disk,
            memory,
            layers: Layers::new(view),
            applied: record,
            has_failed: false,
        })
    }

    pub fn rows(&self) -> &dyn Rows {
        &self.layers
    }

    /// The last record that was applied. After opening it is that of the last checkpoint.
    pub fn applied(&self) -> RecordNumber {
        self.applied
    }

    /// The last record of the last checkpoint. The state needs none of the log's records up to it.
    pub fn saved(&self) -> RecordNumber {
        self.layers.saved.position.record
    }

    /// The sums of the state as it was at [`saved`](Self::saved).
    pub fn sums(&self) -> &Sums {
        &self.layers.saved.sums
    }

    /// The room that is left in the state's file.
    pub fn unused(&self) -> Unused {
        Unused {
            disk: self.disk.clone(),
            stored: self.sums().bytes(),
        }
    }

    /// Applies the log's next record, as [`colossal_core::apply`] does. Numbers may have gaps.
    pub fn apply(&mut self, entry: Entry) -> colossal_core::Result<Applied> {
        if self.has_failed {
            return Err(io::Error::from(Error::Failed).into());
        }
        let number = entry.number;
        if number <= self.applied {
            self.has_failed = true;
            let what = format!("record {} after {}", number.0, self.applied.0);
            return Err(io::Error::new(io::ErrorKind::InvalidInput, what).into());
        }
        let result = colossal_core::apply(&mut self.layers, entry);
        self.has_failed = matches!(result, Err(colossal_core::Error::Rows(_)));
        self.applied = number;
        result
    }

    pub fn room(&self) -> Room {
        if self.layers.recent.bytes < self.memory.changes / 2 {
            Room::Enough
        } else if self.layers.writing.is_none() {
            Room::Low
        } else {
            Room::None
        }
    }

    /// Takes the state through the last record that was applied, to be written while more are
    /// applied. None if one is under way or nothing was applied since the last. The log must have
    /// that record on disk, or the state would be ahead of it after a crash.
    pub fn checkpoint(&mut self) -> Result<Option<Checkpoint>> {
        if self.has_failed {
            return Err(Error::Failed);
        }
        if self.layers.writing.is_some() || self.applied == self.saved() {
            return Ok(None);
        }
        let changes = Arc::new(std::mem::take(&mut self.layers.recent));
        self.layers.writing = Some(changes.clone());
        Ok(Some(Checkpoint {
            database: self.layers.saved.database().clone(),
            changes,
            position: Position {
                record: self.applied,
                ..self.layers.saved.position
            },
        }))
    }

    /// Reads from the checkpoint from now on. Drop `written` on another thread, which takes a while.
    pub fn finish(&mut self, written: &Written) -> Result<()> {
        // It may be one of the state before `replace`.
        let is_own = |writing: &Arc<Changes>| Arc::ptr_eq(writing, &written.changes);
        if self.layers.writing.as_ref().is_some_and(is_own) {
            self.layers.saved = View::new(self.layers.saved.database().clone())?;
            self.layers.writing = None;
        }
        Ok(())
    }

    /// A copy of the last checkpoint for another node.
    pub fn copy(&self) -> Result<Outgoing> {
        Outgoing::new(View::new(self.layers.saved.database().clone())?)
    }

    /// Begins to take in another node's copy, beside this state. There can be one at a time, so a
    /// whole one goes that hasn't taken the state's place. The log mustn't start after it already.
    pub fn receive(&self) -> Result<Incoming> {
        let log = self.layers.saved.position.log;
        Incoming::new(self.disk.clone(), log, self.memory)
    }

    /// Puts a copy in the place of this state. The log on disk must start after its record.
    pub fn replace(&mut self, copy: Whole) -> Result<()> {
        // Whatever fails here, this state no longer fits its log.
        self.has_failed = true;
        let record = copy.record();
        copy.publish()?;
        let log = Log {
            id: self.layers.saved.position.log,
            trimmed: record,
            last: record,
        };
        *self = Self::open_on(self.disk.clone(), log, self.memory)?;
        Ok(())
    }
}

/// Opens the file of the state, after whatever a crash left was settled.
fn open_database(disk: &dyn Disk, log: Log, memory: Memory) -> Result<Database> {
    disk.remove(Name::Half)?;
    settle_copy(disk, log, memory)?;
    if !disk.has(Name::State)? {
        if log.trimmed != RecordNumber(0) {
            let state = RecordNumber(0);
            return Err(Error::WrongLog { state });
        }
        make_empty(disk, log, memory)?;
    }
    disk.open(Name::State, &builder(memory.cache))
}

/// A crash can leave a whole copy that hasn't taken the state's place. It does so now if the log
/// says that it starts there, and is thrown away if the log never heard of it.
fn settle_copy(disk: &dyn Disk, log: Log, memory: Memory) -> Result<()> {
    if !disk.has(Name::Whole)? {
        return Ok(());
    }
    let database = disk.open(Name::Whole, &builder(memory.cache))?;
    let Position { log: id, record } = View::new(Arc::new(database))?.position;
    if id == log.id && record == log.trimmed {
        disk.rename(Name::Whole, Name::State)?;
    } else {
        disk.remove(Name::Whole)?;
    }
    Ok(disk.sync()?)
}

/// Makes the state before the first record. It gets its name when it is whole, as a copy does.
fn make_empty(disk: &dyn Disk, log: Log, memory: Memory) -> Result<()> {
    let database = disk.open(Name::Half, &builder(memory.cache))?;
    let transaction = database.begin_write()?;
    drop(database::rows(&transaction)?);
    let position = Position {
        log: log.id,
        record: RecordNumber(0),
    };
    database::finish(transaction, position, &Sums::EMPTY)?;
    database.close()?;
    disk.rename(Name::Half, Name::State)?;
    Ok(disk.sync()?)
}

/// Room in the state's file where rows were deleted. The file keeps it, and new rows go there first.
#[derive(Debug)]
pub struct Unused {
    disk: Arc<dyn Disk>,
    stored: u64,
}

impl Unused {
    /// About how many bytes redb's tree takes for each that is stored: 1.4 to 2.4, by the rows. Only
    /// a walk through the whole tree tells exactly.
    const TREE: u64 = 2;

    /// Finds out how many bytes that is, as of the last checkpoint. It asks the disk.
    pub fn measure(&self) -> io::Result<u64> {
        let taken = self.disk.taken(Name::State)?;
        Ok(taken.saturating_sub(Self::TREE * self.stored))
    }
}

/// The state through one record, before it is on disk.
pub struct Checkpoint {
    database: Arc<Database>,
    changes: Arc<Changes>,
    position: Position,
}

/// A checkpoint that is on disk.
#[derive(Debug)]
pub struct Written {
    changes: Arc<Changes>,
}

impl Checkpoint {
    /// Returns when all of it is durable. After an error the store has to be opened again.
    pub fn write(self) -> Result<Written> {
        database::write(&self.database, &self.changes, self.position)?;
        Ok(Written {
            changes: self.changes,
        })
    }
}

impl fmt::Debug for Store {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Store")
            .field("applied", &self.applied)
            .field("saved", &self.saved())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Checkpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Checkpoint")
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}
