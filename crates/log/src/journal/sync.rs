//! Waiting for the disk. Every sync goes through here, so that a simulation can do without them.

use std::fs::File;
use std::path::Path;

use crate::Result;

/// Returns when the file's content is durable.
pub(super) fn sync_data(file: &File) -> Result<()> {
    if waits() {
        file.sync_data()?;
    }
    Ok(())
}

/// Returns when the file is durable, with all that the system knows about it.
pub(super) fn sync_all(file: &File) -> Result<()> {
    if waits() {
        file.sync_all()?;
    }
    Ok(())
}

/// Returns when the name that `path` has in its directory is durable.
pub(super) fn sync_dir(path: &Path) -> Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    sync_all(&File::open(dir.unwrap_or(Path::new(".")))?)
}

#[cfg(not(feature = "faults"))]
pub(super) fn waits() -> bool {
    true
}

#[cfg(feature = "faults")]
pub(super) use crate::faults::waits;
