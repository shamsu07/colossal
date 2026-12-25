//! Opening a journal: making a new one, or reading back what a crash left of one.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use super::frame::push_frame;
use super::groups::parse;
use super::sync::{sync_all, sync_dir};
use super::zeros::uncache_after;
use super::{FORMAT, Journal, MIN_REWRITE, Saved};
use crate::{Error, Result};

/// Keep the lock through validation, repair and replacement, even on early errors.
#[derive(Debug)]
pub(super) struct Locked(File);

impl Locked {
    pub(super) fn new(file: File) -> io::Result<Self> {
        file.try_lock().map_err(io::Error::from)?;
        Ok(Self(file))
    }

    pub(super) fn at(file: File, path: &Path) -> io::Result<Self> {
        let file = Self::new(file)?;
        // A concurrent rewrite could have replaced this inode while we opened it.
        let locked = file.metadata()?;
        let current = fs::metadata(path)?;
        if (locked.dev(), locked.ino()) != (current.dev(), current.ino()) {
            return Err(ErrorKind::WouldBlock.into());
        }
        Ok(file)
    }

    #[cfg(any(test, feature = "faults"))]
    pub(super) fn reopen(&mut self, file: File) {
        self.0 = file;
    }
}

impl std::ops::Deref for Locked {
    type Target = File;

    fn deref(&self) -> &File {
        &self.0
    }
}

impl std::ops::DerefMut for Locked {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.0
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // Another thread may be spawning a child. Release the advisory lock now even
        // if an inherited descriptor still awaits close-on-exec.
        let _ = self.0.unlock();
    }
}

/// Whose logs a journal holds. Its header binds the file to this.
struct Layout<'a> {
    depth: u8,
    /// The one partition of a runtime that stands alone. A node's journal holds them all.
    prefix: Option<u64>,
    node: u64,
    members: &'a [u64],
}

impl Layout<'_> {
    fn encode(&self) -> Vec<u8> {
        let mut layout = vec![self.depth, u8::from(self.prefix.is_some())];
        layout.extend(self.prefix.unwrap_or_default().to_le_bytes());
        layout.extend(self.node.to_le_bytes());
        let mut members = self.members.to_vec();
        members.sort_unstable();
        for member in members {
            layout.extend(member.to_le_bytes());
        }
        layout
    }

    /// Opens the journal's file, or makes one, and returns what it holds.
    fn open_file(&self, path: &Path) -> Result<(Locked, Vec<u8>)> {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        let (file, new) = match options.open(path) {
            Ok(file) => (file, false),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                self.check_fresh(path)?;
                (options.create_new(true).open(path)?, true)
            }
            Err(err) => return Err(err.into()),
        };
        let mut file = Locked::at(file, path)?;
        // A failed write can leave its pages in the cache, where they pass for durable.
        uncache_after(&file, 0);
        if !new {
            return Ok((file, fs::read(path)?));
        }
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(io::Error::other)?;
        let bytes = header(u128::from_le_bytes(id), &self.encode());
        file.write_all(&bytes)?;
        Ok((file, bytes))
    }

    /// A missing journal alongside old stores is an incomplete restore or a pre-shared-WAL node.
    /// Neither can safely start a new consensus history.
    fn check_fresh(&self, path: &Path) -> Result<()> {
        for left in ["archive", "rewriting", "next", "store"] {
            if path.with_extension(left).try_exists()? {
                return Err(Error::Corrupt(
                    "journal: missing beside existing files".into(),
                ));
            }
        }
        if self.prefix.is_some() {
            return Ok(());
        }
        let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
        for entry in fs::read_dir(dir.unwrap_or(Path::new(".")))? {
            let name = entry?.file_name();
            let name = name.as_encoded_bytes();
            if name.starts_with(b"partition-")
                || (name.starts_with(b".colossal-")
                    && (name.ends_with(b".ready") || name.ends_with(b".receiving")))
            {
                return Err(Error::Corrupt(
                    "journal: existing partition files require migration or a complete restore"
                        .into(),
                ));
            }
        }
        Ok(())
    }
}

impl Journal {
    #[cfg(test)]
    pub(crate) fn open(path: &Path) -> Result<(Self, BTreeMap<u64, Saved>)> {
        Self::open_node(path, 1, 3, &[1])
    }

    pub fn open_node(
        path: &Path,
        node: u64,
        depth: u8,
        members: &[u64],
    ) -> Result<(Self, BTreeMap<u64, Saved>)> {
        Self::open_at(
            path,
            &Layout {
                depth,
                prefix: None,
                node,
                members,
            },
        )
    }

    pub fn open_partition(
        path: &Path,
        node: u64,
        depth: u8,
        prefix: u64,
        members: &[u64],
    ) -> Result<(Self, BTreeMap<u64, Saved>)> {
        Self::open_at(
            path,
            &Layout {
                depth,
                prefix: Some(prefix),
                node,
                members,
            },
        )
    }

    fn open_at(path: &Path, layout: &Layout) -> Result<(Self, BTreeMap<u64, Saved>)> {
        if !layout.members.contains(&layout.node) {
            return Err(Error::NotMember(layout.node));
        }
        let (file, bytes) = layout.open_file(path)?;
        let found = parse(&bytes)?;
        let layout = layout.encode();
        if layout != found.layout {
            return Err(Error::Corrupt(
                "journal: node, membership or partition layout changed".into(),
            ));
        }
        let mut reserved = bytes.len() as u64;
        if found.torn {
            file.set_len(found.len)?;
            reserved = found.len;
        }
        // A process kill can leave a complete append or a rewrite rename only in
        // the OS cache. Make the recovered log durable before promoting any store.
        sync_all(&file)?;
        sync_dir(path)?;
        uncache_after(&file, found.len);
        let (saved, groups) = found
            .groups
            .into_iter()
            .map(|(id, (saved, group))| ((id, saved), (id, group)))
            .unzip();
        let mut journal = Self {
            path: path.to_path_buf(),
            file,
            id: found.id,
            header: header(found.id, &layout),
            len: found.len,
            reserved,
            synced: found.len,
            groups,
            rewrite_at: MIN_REWRITE,
            next: None,
            preparing: false,
            stopped: false,
            sample: None,
        };
        // Until a file has a mark, nothing tells its synced frames from a torn write.
        if !found.marked || journal.header != found.header {
            journal.rewrite()?;
        }
        Ok((journal, saved))
    }
}

fn header(id: u128, layout: &[u8]) -> Vec<u8> {
    let mut body = FORMAT.to_vec();
    body.extend(id.to_le_bytes());
    body.extend(layout);
    let mut frame = Vec::new();
    push_frame(&mut frame, &body);
    frame
}
