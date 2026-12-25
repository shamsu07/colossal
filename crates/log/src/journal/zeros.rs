//! The zeros that a file of the journal ends in, for batches to overwrite.
//!
//! They must not stay in the page cache, which would hold them in large folios. Batches near each
//! other would then share one, and each would wait until the others in it are written. A batch
//! written where nothing is cached gets folios of its own.

use std::fs::File;
use std::os::unix::fs::FileExt as _;

use super::frame::PAGE;
use super::sync::{sync_data, waits};
use crate::Result;

/// Writes `count` zeros from the first page after `end` on, and returns where they end. Everything
/// written to the file so far is durable then.
pub(super) fn add_zeros(file: &File, end: u64, count: usize) -> Result<u64> {
    let start = end.next_multiple_of(PAGE as u64);
    if waits() {
        file.write_all_at(&vec![0; count], start)?;
        sync_data(file)?;
    } else {
        // These read as zeros too, and a simulation doesn't write gigabytes of them.
        file.set_len(start)?;
        file.set_len(start + count as u64)?;
    }
    // Only what is on disk can leave the cache.
    uncache_after(file, end);
    Ok(start + count as u64)
}

/// Drops the pages after `end` from the page cache. Batches only take longer if that fails.
#[cfg(target_os = "linux")]
pub(super) fn uncache_after(file: &File, end: u64) {
    use rustix::fs::{Advice, fadvise};

    let start = end.next_multiple_of(PAGE as u64);
    let _ = fadvise(file, start, None, Advice::DontNeed);
}

#[cfg(not(target_os = "linux"))]
pub(super) fn uncache_after(_: &File, _: u64) {}
