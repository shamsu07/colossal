//! Rewriting the journal to a new file, and that file, filled with zeros ahead of it.

use std::fs::{self, OpenOptions};
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};

use super::frame::{PAGE, mark, next_frame, push_frame};
use super::groups::{Span, read_span};
use super::sync::{sync_all, sync_dir};
use super::zeros::add_zeros;
use super::{BASE, COMPACT, Journal, Locked, MIN_REWRITE, RESERVE};
use crate::{Error, Result};

/// How many zeros go to the disk at once. More would hold up the commits beside them for longer.
const PIECE: usize = 256 << 10;

#[derive(Debug)]
pub struct Next {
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
    pub fn extend(&mut self) -> Result<()> {
        let file = match &mut self.file {
            Some(file) => file,
            file => file.insert(create(&self.path)?),
        };
        self.len = add_zeros(file, self.len, PIECE)?;
        Ok(())
    }

    pub fn is_ready(&self) -> bool {
        self.len >= MIN_REWRITE
    }
}

impl Journal {
    /// Writes the live frames to a new file, which takes the old one's place. Each group's go
    /// together: its snapshot, which starts the group's log there, its entries and its hard
    /// state. A mark follows them, since the new file is synced before it takes that place.
    pub(super) fn rewrite(&mut self) -> Result<()> {
        let mut bytes = self.header.clone();
        let file = &self.file;
        for group in self.groups.values_mut() {
            if let Some(span) = &mut group.snapshot {
                let frame = read_span(file, *span)?;
                let mut body = next_frame(&mut frame.as_slice())?
                    .ok_or_else(|| Error::Corrupt("journal: a live frame changed".into()))?
                    .to_vec();
                if body[0] == COMPACT {
                    body[0] = BASE;
                }
                let at = bytes.len() as u64;
                push_frame(&mut bytes, &body);
                *span = Span {
                    at,
                    len: bytes.len() as u64 - at,
                };
            }
            for span in group.entries.iter_mut().chain(&mut group.state) {
                let at = bytes.len() as u64;
                let frame = read_span(file, *span)?;
                next_frame(&mut frame.as_slice())?
                    .ok_or_else(|| Error::Corrupt("journal: a live frame changed".into()))?;
                bytes.extend(frame);
                span.at = at;
            }
        }
        bytes.extend(mark(self.id, 0, 0));
        let len = bytes.len() as u64;
        bytes.resize(bytes.len().next_multiple_of(PAGE), 0);
        let next = self.next.take();
        let (new, file, reserved) = if let Some(Next { path, file, len }) = next {
            (path, file.expect("a ready file"), len)
        } else {
            let new = self.path.with_extension("rewriting");
            let file = create(&new)?;
            let reserved = add_zeros(&file, len, RESERVE)?;
            (new, file, reserved)
        };
        file.write_all_at(&bytes, 0)?;
        sync_all(&file)?;
        fs::rename(&new, &self.path)?;
        // A renamed file survives a machine crash only once its directory entry is on disk too.
        sync_dir(&self.path)?;
        self.file = file;
        self.len = len;
        self.synced = len;
        self.reserved = reserved.max(len);
        Ok(())
    }
}

fn create(path: &Path) -> Result<Locked> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).truncate(true).create(true);
    Ok(Locked::new(options.open(path)?)?)
}
