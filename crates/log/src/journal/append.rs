//! A batch at the end of the journal, which a thread can write while others write those around it.
//!
//! Each write waits for its own pages alone. An `fdatasync` would also wait for whatever the other
//! threads have started since, and two batches in one page would wait for each other, so every batch
//! fills pages of its own.

use std::fs::OpenOptions;
use std::os::unix::fs::FileExt as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::Result;

#[derive(Debug)]
pub struct Append {
    pub(super) path: PathBuf,
    pub(super) at: u64,
    /// Where its frames end. Zeros fill the rest of the last page.
    pub(super) end: u64,
    pub(super) bytes: Vec<u8>,
    pub(super) took: Duration,
}

impl Append {
    /// Returns once the batch is durable. The ones before it may not be.
    pub fn write(&mut self) -> Result<()> {
        let start = Instant::now();
        // Linux reports a failed write once to each open file. Threads that shared one could take
        // each other's failures, and a lost batch would pass for durable.
        let mut options = OpenOptions::new();
        options.write(true);
        #[cfg(target_os = "linux")]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_DSYNC);
        let file = options.open(&self.path)?;
        file.write_all_at(&self.bytes, self.at)?;
        #[cfg(not(target_os = "linux"))]
        file.sync_data()?;
        self.took = start.elapsed();
        Ok(())
    }
}
