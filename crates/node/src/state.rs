//! This machine's state: from a committed entry of the log to an applied record, and from there to
//! a checkpoint, which lets the log be trimmed.

use std::collections::VecDeque;

use colossal_core::{Entry, RecordNumber, Refusal, Rows};
use colossal_log::{Archive, Covered, Replica};
use colossal_store::{Room, Store, Whole, Written, decode_record};
use raft::eraftpb;

use crate::Result;
use crate::chore::Kind;
use crate::work::News;

/// A checkpoint is taken after so many ticks, a minute, if anything was applied.
pub(crate) const CHECKPOINT: u64 = 600;
/// The same while the disk is full, since what was deleted leaves room only after a checkpoint.
pub(crate) const CHECKPOINT_IF_FULL: u64 = 50;

pub(crate) struct State {
    pub(crate) store: Store,
    /// Committed, but not applied yet, because the store has no room.
    waiting: VecDeque<eraftpb::Entry>,
    /// The last entry of the log that is applied, which may be one without a record.
    applied: u64,
    /// None while it is being written to.
    archive: Option<Archive>,
    /// How many bytes of the archive are to go, if any.
    surplus: Option<u64>,
    /// How much of the log is kept until a checkpoint, in bytes.
    log_bytes: usize,
    /// The tick of the last checkpoint.
    checkpoint_at: u64,
    #[cfg(feature = "faults")]
    pub(crate) history: Vec<Entry>,
}

/// What came of a record, or why it was refused.
pub(crate) struct Applied {
    pub(crate) number: RecordNumber,
    pub(crate) news: News,
    pub(crate) result: Result<colossal_core::Applied, Refusal>,
}

impl State {
    pub(crate) fn new(store: Store, archive: Archive, log_bytes: usize) -> Self {
        Self {
            waiting: VecDeque::new(),
            applied: store.applied().0,
            store,
            archive: Some(archive),
            surplus: None,
            log_bytes,
            checkpoint_at: 0,
            #[cfg(feature = "faults")]
            history: Vec::new(),
        }
    }

    pub(crate) fn rows(&self) -> &dyn Rows {
        self.store.rows()
    }

    pub(crate) fn applied(&self) -> u64 {
        self.applied
    }

    pub(crate) fn has_room(&self) -> bool {
        self.store.room() != Room::None
    }

    pub(crate) fn committed(&mut self, entries: Vec<eraftpb::Entry>) {
        self.waiting.extend(entries);
    }

    /// The next entry to apply, if there is one and room for it.
    pub(crate) fn next(&mut self) -> Option<eraftpb::Entry> {
        self.has_room().then(|| self.waiting.pop_front())?
    }

    pub(crate) fn apply(&mut self, entry: &eraftpb::Entry) -> Result<Option<Applied>> {
        self.applied = entry.index;
        if !has_record(entry) {
            return Ok(None);
        }
        let entry = read(self.rows(), entry)?;
        let number = entry.number;
        let news = News::from(&entry.record);
        #[cfg(feature = "faults")]
        self.history.push(entry.clone());
        let result = match self.store.apply(entry) {
            Ok(applied) => Ok(applied),
            Err(colossal_core::Error::Refused(refusal)) => Err(refusal),
            Err(colossal_core::Error::Rows(error)) => return Err(error.into()),
        };
        Ok(Some(Applied {
            number,
            news,
            result,
        }))
    }

    pub(crate) fn shrink_archive(&mut self, bytes: u64) {
        self.surplus = (bytes > 0).then_some(bytes);
    }

    /// Begins to delete the oldest of the archive, if it is too large.
    pub(crate) fn begin_shrinking(&mut self) -> Option<Kind> {
        let surplus = self.surplus.take_if(|_| self.archive.is_some())?;
        Some(Kind::Shrink(self.archive.take()?, surplus))
    }

    pub(crate) fn shrunk(&mut self, archive: Archive) {
        self.archive = Some(archive);
    }

    /// Begins a checkpoint if none is under way, and it is time for one: so many ticks after the
    /// last, or before that.
    pub(crate) fn begin_checkpoint(
        &mut self,
        replica: &mut Replica,
        (tick, pause): (u64, u64),
    ) -> Result<Option<Kind>> {
        let is_due = self.store.room() == Room::Low
            || replica.wants_snapshot(self.log_bytes)
            || tick >= self.checkpoint_at + pause;
        // A log that starts after a copy no longer has what this state would cover.
        if !is_due || self.archive.is_none() || replica.restoring() {
            return Ok(None);
        }
        self.checkpoint_at = tick;
        let Some(checkpoint) = self.store.checkpoint()? else {
            return Ok(None);
        };
        let covered = replica.cover(self.store.applied().0);
        let archive = self.archive.take();
        Ok(archive.map(|archive| Kind::Checkpoint(checkpoint, archive, covered)))
    }

    /// The checkpoint is on disk, so the log needn't hold what it covers.
    pub(crate) fn checkpointed(
        &mut self,
        replica: &mut Replica,
        (written, archive, covered): (Written, Archive, Covered),
    ) -> Result<Kind> {
        self.archive = Some(archive);
        self.store.finish(&written)?;
        // Not if a copy took the state's place meanwhile, with a log that starts later.
        let through = covered.entries.last().map(|entry| entry.index);
        if let Some(through) = through.filter(|through| *through > replica.snapshot().0) {
            replica.compact(through, Vec::new())?;
        }
        Ok(Kind::Free(written, covered.unused))
    }

    /// Puts another machine's copy in the place of this state. The log starts after it by now.
    pub(crate) fn install(&mut self, copy: Whole) -> Result<()> {
        let RecordNumber(through) = copy.record();
        self.store.replace(copy)?;
        self.waiting.retain(|entry| entry.index > through);
        self.applied = through;
        Ok(())
    }
}

/// The entry with which a leader begins has none.
pub(crate) fn has_record(entry: &eraftpb::Entry) -> bool {
    !entry.data.is_empty()
}

/// The record in an entry, once those before it are applied to these rows.
pub(crate) fn read(rows: &dyn Rows, entry: &eraftpb::Entry) -> Result<Entry> {
    let mut bytes = entry.data.as_slice();
    let (stamp, record) = decode_record(rows, &mut bytes)?;
    if !bytes.is_empty() {
        return Err(colossal_store::Error::Damaged("entry with more than a record").into());
    }
    Ok(Entry {
        number: RecordNumber(entry.index),
        time: stamp.time,
        record,
    })
}
