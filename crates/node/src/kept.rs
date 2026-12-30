//! What a machine that doesn't run has on its disk, or what a backup of it holds. That is its state,
//! and the log after it.

use std::fmt;
use std::path::Path;

use colossal_core::{Key, RecordNumber, Rows, Time};
use colossal_log::Stopped;
use colossal_store::{Memory, Outgoing, Store};

use crate::log::{GROUP, JOURNAL, extent};
use crate::state::{has_record, read};
use crate::{Error, Result};

mod backup;
mod fill;
mod restore;

pub use backup::{back_up, is_backup};
pub use restore::restore;

/// Nothing goes to the disk, so all that the log changes has to fit.
const MEMORY: Memory = Memory {
    changes: usize::MAX,
    cache: 64 << 20,
};

/// The state with the whole log applied. Nobody else can open the files as long as this is there.
pub struct Kept {
    _journal: Stopped,
    store: Store,
    /// The last one that the machine heard of.
    term: u64,
}

impl Kept {
    /// Reads all of it, and changes nothing. An error means that something is damaged, that parts of it
    /// don't belong together, or that a machine runs with it.
    pub fn open(directory: &Path) -> Result<Self> {
        let journal = journal_in(directory)?;
        let (id, mut groups) = journal.read()?;
        let saved = groups.remove(&GROUP).unwrap_or_default();
        let mut store = Store::open_checked(directory, extent(id, &saved), MEMORY)?;
        let covered = store.applied().0;
        // What a machine has saved may not be committed yet. It counts here, since people may have been
        // told that it is, and nobody else can say.
        for entry in saved.entries.iter().filter(|entry| entry.index > covered) {
            if !has_record(entry) {
                continue;
            }
            let entry = read(store.rows(), entry)?;
            match store.apply(entry) {
                Ok(_) | Err(colossal_core::Error::Refused(_)) => {}
                Err(colossal_core::Error::Rows(error)) => return Err(error.into()),
            }
        }
        let start = saved.snapshot.get_metadata().term;
        let last = saved.entries.last().map_or(start, |entry| entry.term);
        Ok(Self {
            _journal: journal,
            store,
            // It can have died before it had written the term, too.
            term: last.max(saved.state.term),
        })
    }

    /// The state with all that was applied to it here.
    fn pieces(&mut self) -> Result<Outgoing> {
        if let Some(checkpoint) = self.store.checkpoint()? {
            let written = checkpoint.write()?;
            self.store.finish(&written)?;
        }
        Ok(self.store.copy()?)
    }

    /// Of the last record. Nothing that came later is in here. None if nothing ever happened.
    pub fn time(&self) -> Result<Option<Time>> {
        let clock = self.store.rows().get(&Key::Clock)?;
        Ok(clock.map(Time::try_from).transpose()?)
    }

    pub fn last(&self) -> RecordNumber {
        self.store.applied()
    }

    pub fn rows(&self) -> &dyn Rows {
        self.store.rows()
    }
}

pub(crate) fn journal_in(directory: &Path) -> Result<Stopped> {
    let path = directory.join(JOURNAL);
    if !path.try_exists()? {
        return Err(Error::Blank);
    }
    Ok(Stopped::open(&path)?)
}

impl fmt::Debug for Kept {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Kept")
            .field("last", &self.last())
            .finish_non_exhaustive()
    }
}
