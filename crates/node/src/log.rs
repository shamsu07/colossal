//! This machine's log: Raft, and the journal that makes it durable.
//!
//! Several batches can be on their way to the disk at once. They count in the order in which they
//! were taken, since a power cut loses whatever follows a lost one.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;

use colossal_core::RecordNumber;
use colossal_log::{Append, Archive, Journal, Mark, Next, Replica, Saved, Write};
use colossal_store::Store;
use raft::eraftpb::{ConfState, Snapshot, SnapshotMetadata};

use crate::Result;
use crate::chore::Kind;
use crate::newcomer::{End, Life};

/// There is one log so far, and the journal could hold more.
pub(crate) const GROUP: u64 = 0;

/// Its file in the machine's directory.
pub(crate) const JOURNAL: &str = "journal";

/// How many bytes of entries a machine takes from the leader between two batches. This holds the
/// leader's window of 16 appends twice over.
const MOST_UNWRITTEN: usize = 32 << 20;

pub(crate) struct Log {
    pub(crate) life: Life,
    pub(crate) replica: Replica,
    /// None while a chore has it.
    journal: Option<Box<Journal>>,
    /// The batches that chores have, by number.
    under_way: Range<u64>,
    /// Those of them that are durable, but not all before them.
    done: BTreeMap<u64, Written>,
    /// The batch that starts the log anew after another machine's copy.
    installing: Option<u64>,
    /// Ready, for when the journal is back.
    next: Option<Next>,
    /// The bytes of the entries that came from a leader since the last batch was taken.
    unwritten: usize,
}

enum Written {
    Appended(Append),
    /// The journal itself is back already.
    Rewritten,
}

/// What became durable with a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Durable {
    Entries,
    /// The log starts after a copy of the state, which has to take the state's place now.
    Start,
}

/// The parts of a machine that a log on disk gives.
pub(crate) struct Opened {
    pub(crate) log: Log,
    pub(crate) store: Store,
    pub(crate) archive: Archive,
    /// Whether it had none, and hasn't got everything from the others since.
    pub(crate) is_new: bool,
}

impl Log {
    /// Opens the journal in `directory`, and the state that belongs to it with `open_store`.
    pub(crate) fn open(
        directory: &Path,
        id: u64,
        members: &[u64],
        open_store: impl FnOnce(colossal_store::Log) -> colossal_store::Result<Store>,
    ) -> Result<Opened> {
        let path = directory.join(JOURNAL);
        let mark = Mark::of(directory);
        if !path.try_exists()? {
            mark.set()?;
        }
        let (mut journal, mut groups) = Journal::open_node(&path, id, 0, members)?;
        let mut saved = groups.remove(&GROUP).unwrap_or_default();
        let store = open_store(extent(journal.id(), &saved))?;
        let mut archive = journal.archive(GROUP);
        trim(
            &mut saved,
            &mut journal,
            &mut archive,
            store.saved(),
            members,
        )?;
        let log = Self {
            life: Life(journal.id()),
            replica: Replica::new(saved, id, members, GROUP)?,
            journal: Some(Box::new(journal)),
            under_way: 0..0,
            done: BTreeMap::new(),
            installing: None,
            next: None,
            unwritten: 0,
        };
        Ok(Opened {
            log,
            store,
            archive,
            is_new: mark.is_there()?,
        })
    }

    /// The next batch for the journal, if there is anything to write and it may go now.
    pub(crate) fn take_batch(&mut self) -> Option<Kind> {
        let has_room = self.journal.as_ref()?.has_room();
        if !has_room && !self.under_way.is_empty() {
            return None;
        }
        self.unwritten = 0;
        let mut writes = self.replica.take_writes();
        if writes.is_empty() {
            return None;
        }
        let number = self.under_way.end;
        self.under_way.end += 1;
        for write in &mut writes {
            if let Write::Restore(snapshot) = write {
                // The rows came apart from it, and are on disk already.
                *write = Write::Install(snapshot.get_metadata().clone());
                self.installing = Some(number);
            }
        }
        if has_room {
            let journal = self.journal.as_mut()?;
            Some(Kind::Append(number, journal.stage([(GROUP, writes)])))
        } else {
            Some(Kind::Rewrite(number, self.journal.take()?, writes))
        }
    }

    pub(crate) fn appended(&mut self, number: u64, append: Append) {
        self.done.insert(number, Written::Appended(append));
    }

    pub(crate) fn rewritten(&mut self, number: u64, mut journal: Box<Journal>) {
        if let Some(next) = self.next.take() {
            journal.give_next(next);
        }
        self.journal = Some(journal);
        self.done.insert(number, Written::Rewritten);
    }

    /// The next batch in order that is durable. Tell the replica so once what depends on it is done.
    pub(crate) fn next_durable(&mut self) -> Option<Durable> {
        let number = self.under_way.start;
        let written = self.done.remove(&number)?;
        self.under_way.start += 1;
        if let (Written::Appended(append), Some(journal)) = (written, &mut self.journal) {
            journal.appended(&append);
        }
        let is_start = self.installing.take_if(|it| *it == number).is_some();
        Some(if is_start {
            Durable::Start
        } else {
            Durable::Entries
        })
    }

    /// The journal's next file, for a chore to go on with, if it is time to prepare one.
    pub(crate) fn start_next(&mut self) -> Option<Next> {
        self.journal.as_mut()?.start_next()
    }

    /// Takes back a part of the journal's next file, or returns it if there is more to do.
    pub(crate) fn extended(&mut self, next: Next) -> Option<Next> {
        if !next.is_ready() {
            return Some(next);
        }
        match &mut self.journal {
            Some(journal) => journal.give_next(next),
            None => self.next = Some(next),
        }
        None
    }

    /// Makes room for so many bytes of entries from the leader. False if too much waits for the disk
    /// already. The leader sends them again. A message without entries always has room, since the
    /// leader would step down without answers.
    pub(crate) fn make_room(&mut self, bytes: usize) -> bool {
        let has_room = bytes == 0 || self.unwritten < MOST_UNWRITTEN;
        if has_room {
            self.unwritten += bytes;
        }
        has_room
    }

    pub(crate) fn last(&self) -> End {
        self.replica.last().into()
    }

    /// The number of batches that hold everything that the replica wants to have written by now.
    pub(crate) fn batches(&self) -> u64 {
        self.under_way.end + u64::from(self.replica.has_writes())
    }

    pub(crate) fn has_durable(&self, batches: u64) -> bool {
        self.under_way.start >= batches
    }

    /// Whether this machine is behind with writing. If it doesn't lead, its clock then stands still,
    /// so that it doesn't call for elections that it can't take part in.
    pub(crate) fn is_behind(&self) -> bool {
        !self.under_way.is_empty() && self.replica.queued_for_disk()
    }
}

/// What the state on disk has to fit.
pub(crate) fn extent(id: u128, saved: &Saved) -> colossal_store::Log {
    let trimmed = saved.snapshot.get_metadata().index;
    let last = saved.entries.last().map_or(trimmed, |entry| entry.index);
    colossal_store::Log {
        id,
        trimmed: RecordNumber(trimmed),
        last: RecordNumber(last),
    }
}

/// Starts the log where the state on disk ends, as if the last run had come to it. Then they always
/// agree on where a copy of the state ends and the log goes on.
fn trim(
    saved: &mut Saved,
    journal: &mut Journal,
    archive: &mut Archive,
    through: RecordNumber,
    members: &[u64],
) -> Result<()> {
    let through = through.0;
    let Some(last) = saved.entries.iter().position(|it| it.index == through) else {
        return Ok(());
    };
    let metadata = SnapshotMetadata {
        conf_state: Some(ConfState::from((members.to_vec(), Vec::new()))),
        index: through,
        term: saved.entries[last].term,
    };
    let trimmed: Vec<_> = saved.entries.drain(..=last).collect();
    archive.append(&trimmed)?;
    journal.write(GROUP, vec![Write::Compact(metadata.clone())])?;
    journal.sync()?;
    saved.snapshot = Snapshot {
        data: Vec::new(),
        metadata: Some(metadata),
    };
    // It was committed, or the state wouldn't have it.
    saved.state.commit = saved.state.commit.max(through);
    Ok(())
}
