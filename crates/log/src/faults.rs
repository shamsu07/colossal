//! What a simulation needs of a journal: files that are durable at once, so that thousands of power
//! cuts take seconds, and batches that a power cut tears.

use std::fs::OpenOptions;
use std::os::unix::fs::FileExt as _;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{Append, Result};

/// What a disk writes all of or nothing.
const SECTOR: usize = 512;

static WAITS: AtomicBool = AtomicBool::new(true);

/// From now on no journal of this process waits for its disk. So what was written passes for
/// durable, and the simulation has to hold back what a power cut may still take.
pub fn skip_syncs() {
    WAITS.store(false, Ordering::Relaxed);
}

pub(crate) fn waits() -> bool {
    WAITS.load(Ordering::Relaxed)
}

impl Append {
    /// Leaves what a power cut during [`write`](Append::write) could: those sectors that `is_kept`
    /// says, in the order in which they lie.
    pub fn tear(self, mut is_kept: impl FnMut() -> bool) -> Result<()> {
        let file = OpenOptions::new().write(true).open(&self.path)?;
        for (at, sector) in (self.at..).step_by(SECTOR).zip(self.bytes.chunks(SECTOR)) {
            if is_kept() {
                file.write_all_at(sector, at)?;
            }
        }
        Ok(())
    }
}
