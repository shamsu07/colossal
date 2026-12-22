//! The file that takes the journal's place at a rewrite, filled with zeros ahead of it.

use std::os::unix::fs::FileExt as _;
use std::path::PathBuf;

use super::{Locked, MIN_REWRITE, create};
use crate::Result;

/// How many zeros go to the disk at once. More would hold up the commits beside them for longer.
const PIECE: usize = 256 << 10;

pub(crate) struct Next {
    pub(super) path: PathBuf,
    /// Opened by the first piece.
    pub(super) file: Option<Locked>,
    pub(super) len: u64,
}

impl Next {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            len: 0,
        }
    }

    /// Writes and syncs one more piece. Nothing that a crash left in the file outlives the first.
    pub(crate) fn extend(&mut self) -> Result<()> {
        let file = match &mut self.file {
            Some(file) => file,
            file => file.insert(create(&self.path)?),
        };
        file.write_all_at(&vec![0; PIECE], self.len)?;
        file.sync_data()?;
        self.len += PIECE as u64;
        Ok(())
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.len >= MIN_REWRITE
    }
}
