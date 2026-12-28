//! All that ever happened on a machine that doesn't run, from the first record on.

use std::path::Path;

use colossal_core::{Entry, RecordNumber, Rows};
use colossal_log::history;
use colossal_store::{Log, Memory, Room, Store};

use crate::kept::journal_in;
use crate::log::{GROUP, extent};
use crate::state::{has_record, read};
use crate::{Error, Result};

const MEMORY: Memory = Memory {
    changes: 64 << 20,
    cache: 64 << 20,
};

/// The last record of the machine in `directory`, which must not run.
pub fn last_record(directory: &Path) -> Result<RecordNumber> {
    let (id, mut groups) = journal_in(directory)?.read()?;
    let saved = groups.remove(&GROUP).unwrap_or_default();
    Ok(extent(id, &saved).last)
}

/// Shows each record of the machine in `directory` together with the state that it found. That is made
/// anew in `scratch`, which is empty, and takes as much room there as it does in the machine. The
/// machine must not run, and nothing of it is changed.
///
/// Returns the first record that is missing, if one is. Nothing after that is shown.
pub fn go_through(
    directory: &Path,
    scratch: &Path,
    mut visit: impl FnMut(&dyn Rows, &Entry) -> Result<()>,
) -> Result<Option<RecordNumber>> {
    // This state has no log of its own that it could be mixed up with.
    let log = Log {
        id: 0,
        trimmed: RecordNumber(0),
        last: RecordNumber(0),
    };
    let mut store = Store::open(scratch, log, MEMORY)?;
    let found = history::<Error>(&directory.join("journal"), 0, GROUP, |entry| {
        if !has_record(&entry) {
            return Ok(());
        }
        let entry = read(store.rows(), &entry)?;
        visit(store.rows(), &entry)?;
        match store.apply(entry) {
            Ok(_) | Err(colossal_core::Error::Refused(_)) => {}
            Err(colossal_core::Error::Rows(error)) => return Err(error.into()),
        }
        if store.room() != Room::Enough
            && let Some(checkpoint) = store.checkpoint()?
        {
            store.finish(&checkpoint.write()?)?;
        }
        Ok(())
    })?;
    Ok(found.gap.map(RecordNumber))
}
