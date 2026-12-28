//! Two servers with one directory would destroy each other's data, so each takes its own first.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use super::{Error, Result};

const LAST_CHILD: Duration = Duration::from_secs(1);

/// Takes the directory for this server, as long as the file is open.
pub(super) fn hold(directory: &Path) -> Result<File> {
    let file = File::open(directory)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            // A child that a server was about to start when it was killed has it for a moment.
            Err(TryLockError::WouldBlock) if start.elapsed() < LAST_CHILD => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => {
                let directory = directory.to_owned();
                return Err(Error::InUse { directory });
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}
