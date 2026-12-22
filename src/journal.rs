//! A node's Raft logs on disk: one file for the logs of all its groups, and an archive of the
//! entries compaction trims.
//!
//! The groups share the file so that one sync makes what all of them wrote durable, as TiKV's
//! raft-engine shares one log among a store's regions (L2-D2). A versioned header binds the file
//! to its stores and topology. Each frame holds a checked length and a checksummed body that
//! names its kind and group and holds a protobuf. An `Entry`
//! replaces the group's entries from its index on, a `HardState` replaces the group's, and a
//! `Snapshot` starts the group's log, after the entries it covers or in place of all of them.
//!
//! The file ends in zeros that appends overwrite, as in `PostgreSQL`'s log (L2-D2). A sync that also
//! has to record new blocks and a new length waits for the file system's own log. On a cloud disk
//! that took 2.9 ms instead of 0.9 ms.
//!
//! Opening discards only what a power cut can leave: a last write that isn't all there. Its missing
//! sectors are still zero, as etcd tells a torn record. Each batch starts with a mark that says the
//! ones before it were synced, so damage with a mark after it is never taken for a torn write. Any
//! other damage requires repair.
//!
//! Frames that later ones replace stay in the file until it is rewritten. Once the file is more
//! than twice what is live, and at least 64 MiB, a sync writes the live frames to a new file and
//! renames it over the old one, so a crash leaves one or the other whole. Redis rewrites its
//! append-only file on the same rule.
//!
//! Compacting a group first appends the entries it trims to the group's archive, so that its whole
//! history stays on disk for replay (L2-D5, L7-D1). A group's archive is a directory of segments:
//! files of frames, each named by the index of its first entry. A segment is synced before the log
//! records the compaction. Each opening starts a new segment, as does a segment that has grown past
//! 64 MiB, so the only damage a segment can have is a tail its last append didn't finish, whose
//! entries the log still holds.
//!
//! After a failed write, memory may not match the file, so the journal refuses everything until it
//! is opened again.

pub(crate) mod archive;
mod frame;
mod groups;
mod offline;
#[cfg(test)]
mod tests;

use frame::{encode_frame, mark, next_frame, push_frame};
use groups::{Group, Parsed, Span, parse, read_span};
pub(crate) use offline::{Inspection, history};

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::mem;
use std::os::unix::fs::{FileExt as _, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use prost::Message;
use raft::eraftpb::{Entry, HardState, Snapshot};

use crate::{Error, Result};

/// A file smaller than this isn't worth the syncs of rewriting.
const MIN_REWRITE: u64 = 64 << 20;

/// Coalesce small appends across partitions without accumulating a whole
/// node's worth of large frames. Never split a frame to meet this target.
const APPEND_TARGET: usize = 64 << 10;

/// How many zeros go after the last frame when the file has run out of them. More would hold up the
/// sync that writes them for longer, and fewer would hold up more syncs.
const RESERVE: usize = 4 << 20;

/// A segment of the archive that has grown past this is followed by a new one, so that a reader
/// holds one segment at a time. etcd cuts its log into files of 64 MB.
const SEGMENT: u64 = 64 << 20;

/// What a frame holds.
const ENTRY: u8 = 0;
const STATE: u8 = 1;
const COMPACT: u8 = 2;
const RESTORE: u8 = 3;
/// A snapshot that replaces the log and requires a local store checkpoint.
/// Used by rewrites and by peer transfers with a separately synced store.
const BASE: u8 = 4;
/// Starts a batch, once every batch before it is durable. Holds the journal's id, which agents
/// can't know, so nothing they write passes for one.
const MARK: u8 = 5;

const FORMAT: &[u8; 8] = b"COLWAL\0\x02";

/// The kind and the group, before a frame's protobuf.
const HEADER: usize = 9;

pub(crate) struct Journal {
    path: PathBuf,
    file: Locked,
    id: u128,
    header: Vec<u8>,
    /// Where the next frame goes.
    len: u64,
    /// The file's length, which is zeros from `len` on.
    reserved: u64,
    /// Whether everything written is durable, so that the next batch starts with a mark.
    synced: bool,
    groups: BTreeMap<u64, Group>,
    /// The length at which the file may be mostly dead: twice what was live when last counted.
    rewrite_at: u64,
    /// Set while a change may write, and left set if it fails.
    stopped: bool,
    pub(crate) sample: Option<JournalSample>,
}

/// Successful journal operations since the last TCP server sample.
#[derive(Default)]
pub(crate) struct JournalSample {
    pub(crate) bytes: u64,
    pub(crate) appends: u64,
    pub(crate) append: Duration,
    pub(crate) compactions: u64,
    pub(crate) syncs: u64,
    pub(crate) sync: Duration,
    pub(crate) longest: Duration,
    pub(crate) rewrites: u64,
}

/// What the journal holds of one group: the snapshot its log starts from, the entries after it,
/// and its hard state.
#[derive(Debug, Default)]
pub(crate) struct Saved {
    pub(crate) snapshot: Snapshot,
    pub(crate) entries: Vec<Entry>,
    pub(crate) state: HardState,
}

/// A change to a group's log, for [`Journal::write`].
#[derive(Debug)]
pub(crate) enum Write {
    /// Replaces the entries from the first one's index on.
    Entries(Vec<Entry>),
    State(HardState),
    /// Starts the log from a snapshot of what the entries it covers built. The entries, all that the
    /// log holds through the snapshot, go to the archive.
    Compact(Arc<Snapshot>, Arc<Vec<Entry>>),
    /// Starts the log from a snapshot that a leader sent in place of entries this log lacks or
    /// holds differently.
    Restore(Snapshot),
    /// As Restore, with the peer's state in a durable checkpoint instead of the frame.
    Install(Snapshot),
}

/// Keep the lock through validation, repair and replacement, even on early errors.
struct Locked(File);

impl Locked {
    fn new(file: File) -> io::Result<Self> {
        file.try_lock().map_err(io::Error::from)?;
        Ok(Self(file))
    }

    fn at(file: File, path: &Path) -> io::Result<Self> {
        let file = Self::new(file)?;
        // A concurrent rewrite could have replaced this inode while we opened it.
        let locked = file.metadata()?;
        let current = fs::metadata(path)?;
        if (locked.dev(), locked.ino()) != (current.dev(), current.ino()) {
            return Err(ErrorKind::WouldBlock.into());
        }
        Ok(file)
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

impl Journal {
    #[cfg(test)]
    pub(crate) fn open(path: &Path) -> Result<(Self, BTreeMap<u64, Saved>)> {
        Self::open_node(path, 1, 3, &[1])
    }

    pub(crate) fn open_node(
        path: &Path,
        node: u64,
        depth: u8,
        members: &[u64],
    ) -> Result<(Self, BTreeMap<u64, Saved>)> {
        Self::open_at(path, node, depth, None, members)
    }

    pub(crate) fn open_partition(
        path: &Path,
        node: u64,
        depth: u8,
        prefix: u64,
        members: &[u64],
    ) -> Result<(Self, BTreeMap<u64, Saved>)> {
        Self::open_at(path, node, depth, Some(prefix), members)
    }

    /// The store must cover the last local compaction and may contain only entries present in
    /// this file. A peer's snapshot includes state and needs no local compaction checkpoint.
    pub(crate) fn store_range(&self, id: u64) -> (u64, u64) {
        self.groups.get(&id).map_or((0, 0), |group| {
            (group.minimum, group.covered + group.entries.len() as u64)
        })
    }

    pub(crate) fn id(&self) -> u128 {
        self.id
    }

    fn open_at(
        path: &Path,
        node: u64,
        depth: u8,
        prefix: Option<u64>,
        members: &[u64],
    ) -> Result<(Self, BTreeMap<u64, Saved>)> {
        if !members.contains(&node) {
            return Err(Error::NotMember(node));
        }
        let mut layout = vec![depth, u8::from(prefix.is_some())];
        layout.extend(prefix.unwrap_or_default().to_le_bytes());
        layout.extend(node.to_le_bytes());
        let mut members = members.to_vec();
        members.sort_unstable();
        for member in members {
            layout.extend(member.to_le_bytes());
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        let (file, new) = match options.open(path) {
            Ok(file) => (file, false),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                check_fresh(path, prefix.is_some())?;
                (options.create_new(true).open(path)?, true)
            }
            Err(err) => return Err(err.into()),
        };
        let mut file = Locked::at(file, path)?;
        let bytes = if new {
            let mut body = FORMAT.to_vec();
            let mut id = [0; 16];
            getrandom::fill(&mut id).map_err(io::Error::other)?;
            body.extend(id);
            body.extend(&layout);
            let mut bytes = Vec::new();
            push_frame(&mut bytes, &body);
            file.write_all(&bytes)?;
            bytes
        } else {
            fs::read(path)?
        };
        let Parsed {
            id,
            layout: recorded,
            len,
            torn,
            groups,
            header,
        } = parse(&bytes)?;
        if layout != recorded {
            return Err(Error::Corrupt(
                "journal: node, membership or partition layout changed".into(),
            ));
        }
        let mut reserved = bytes.len() as u64;
        if torn {
            file.set_len(len)?;
            reserved = len;
        }
        // A process kill can leave a complete append or a rewrite rename only in
        // the OS cache. Make the recovered log durable before promoting any store.
        file.sync_all()?;
        sync_dir(path)?;
        let (saved, groups) = groups
            .into_iter()
            .map(|(id, (saved, group))| ((id, saved), (id, group)))
            .unzip();
        let journal = Self {
            path: path.to_path_buf(),
            file,
            id,
            header: header.to_vec(),
            len,
            reserved,
            synced: true,
            groups,
            rewrite_at: MIN_REWRITE,
            stopped: false,
            sample: None,
        };
        Ok((journal, saved))
    }

    /// Appends `writes` to the log of group `id`, in order. They are durable once synced.
    pub(crate) fn write(&mut self, id: u64, writes: Vec<Write>) -> Result<()> {
        self.write_batch([(id, writes)])
    }

    pub(crate) fn write_batch(
        &mut self,
        groups: impl IntoIterator<Item = (u64, Vec<Write>)>,
    ) -> Result<()> {
        self.change(|journal| {
            let start = journal
                .sample
                .as_ref()
                .map(|_| (Instant::now(), journal.len));
            let mut frames = Vec::new();
            if mem::take(&mut journal.synced) {
                frames = mark(journal.id);
            }
            for (id, writes) in groups {
                for write in writes {
                    journal.write_one(&mut frames, id, write)?;
                }
            }
            journal.append(&mut frames)?;
            if let (Some(sample), Some((start, len))) = (&mut journal.sample, start)
                && journal.len > len
            {
                sample.append += start.elapsed();
                sample.bytes += journal.len - len;
            }
            Ok(())
        })
    }

    fn write_one(&mut self, frames: &mut Vec<u8>, id: u64, write: Write) -> Result<()> {
        match write {
            Write::Entries(entries) => {
                for entry in entries {
                    let span = self.frame(frames, ENTRY, id, &entry);
                    let group = self.groups.entry(id).or_default();
                    let placed = group.entry(entry.index, span);
                    placed.expect("raft-rs appends after the snapshot, with no gap");
                    if frames.len() >= APPEND_TARGET {
                        self.append(frames)?;
                    }
                }
            }
            Write::State(state) => {
                let span = self.frame(frames, STATE, id, &state);
                self.groups.entry(id).or_default().state = Some(span);
            }
            Write::Compact(snapshot, trimmed) => {
                // The archive must be durable before any of this frame reaches the file.
                self.archive(id, &trimmed)?;
                let span = self.frame(frames, COMPACT, id, &*snapshot);
                let group = self.groups.entry(id).or_default();
                let covered = group.compact(snapshot.get_metadata().index, span);
                let covered = covered.expect("the log holds what a snapshot covers");
                assert_eq!(covered, trimmed.len(), "every trimmed entry is archived");
                if let Some(sample) = &mut self.sample {
                    sample.compactions += 1;
                }
            }
            Write::Restore(snapshot) => {
                let span = self.frame(frames, RESTORE, id, &snapshot);
                let group = self.groups.entry(id).or_default();
                group.restore(snapshot.get_metadata().index, span);
            }
            Write::Install(snapshot) => {
                let span = self.frame(frames, BASE, id, &snapshot);
                let group = self.groups.entry(id).or_default();
                let index = snapshot.get_metadata().index;
                group.restore(index, span);
                group.minimum = index;
            }
        }
        if frames.len() >= APPEND_TARGET {
            self.append(frames)?;
        }
        Ok(())
    }

    fn append(&mut self, frames: &mut Vec<u8>) -> Result<()> {
        if frames.is_empty() {
            return Ok(());
        }
        self.file.write_all_at(frames, self.len)?;
        self.len += frames.len() as u64;
        if self.len > self.reserved {
            self.file.write_all_at(&vec![0; RESERVE], self.len)?;
            self.reserved = self.len + RESERVE as u64;
        }
        // A large snapshot must not stay resident while the next group archives.
        if frames.capacity() > 2 * APPEND_TARGET {
            *frames = Vec::new();
        } else {
            frames.clear();
        }
        if let Some(sample) = &mut self.sample {
            sample.appends += 1;
        }
        Ok(())
    }

    /// Adds a frame to `frames`, which go at the end of the file, and returns where it will be.
    fn frame(&self, frames: &mut Vec<u8>, kind: u8, id: u64, message: &impl Message) -> Span {
        let at = self.len + frames.len() as u64;
        encode_frame(frames, HEADER + message.encoded_len(), |out| {
            out.push(kind);
            out.extend(id.to_le_bytes());
            message.encode(out).expect("a Vec grows to fit");
        });
        let len = self.len + frames.len() as u64 - at;
        Span { at, len }
    }

    /// Durably appends `trimmed` to group `id`'s archive.
    fn archive(&mut self, id: u64, trimmed: &[Entry]) -> Result<()> {
        let Some(first) = trimmed.first().map(|entry| entry.index) else {
            return Ok(());
        };
        let mut frames = Vec::new();
        for entry in trimmed {
            encode_frame(&mut frames, entry.encoded_len(), |out| {
                entry.encode(out).expect("a Vec grows to fit");
            });
        }
        let dir = self.path.with_extension("archive").join(id.to_string());
        let group = self.groups.get_mut(&id).expect("a group with entries");
        if group
            .segment
            .as_ref()
            .is_none_or(|(_, len)| *len >= SEGMENT)
        {
            fs::create_dir_all(&dir)?;
            sync_dir(&dir)?;
            sync_dir(
                dir.parent()
                    .expect("the group's directory is in the archive's"),
            )?;
            // A segment of the same name holds only an append the log was never trimmed behind,
            // or the log would start after it.
            let path = dir.join(format!("{first:020}"));
            group.segment = Some((File::create(&path)?, 0));
            sync_dir(&path)?;
        }
        let (segment, len) = group.segment.as_mut().expect("a segment is open");
        segment.write_all(&frames)?;
        segment.sync_data()?;
        *len += frames.len() as u64;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fail_next_write(&mut self) {
        // Use a read-only descriptor to force an I/O error on the next batch.
        self.file.0 = File::open(&self.path).unwrap();
    }

    /// Makes everything written so far durable. Rewrites the file instead, once it is more than
    /// twice what is live and at least `MIN_REWRITE`.
    pub(crate) fn sync(&mut self) -> Result<()> {
        let start = self.sample.as_ref().map(|_| Instant::now());
        self.change(Self::sync_or_rewrite)?;
        self.synced = true;
        if let (Some(sample), Some(start)) = (&mut self.sample, start) {
            let elapsed = start.elapsed();
            sample.syncs += 1;
            sample.sync += elapsed;
            sample.longest = sample.longest.max(elapsed);
        }
        Ok(())
    }

    fn sync_or_rewrite(&mut self) -> Result<()> {
        if self.len >= self.rewrite_at {
            let spans = self.groups.values().flat_map(Group::spans);
            let live: u64 = spans.map(|span| span.len).sum();
            self.rewrite_at = MIN_REWRITE.max(2 * live);
            if live <= self.len / 2 {
                self.rewrite()?;
                if let Some(sample) = &mut self.sample {
                    sample.rewrites += 1;
                }
                return Ok(());
            }
        }
        Ok(self.file.sync_data()?)
    }

    /// Writes the live frames to a new file, which takes the old one's place. Each group's go
    /// together: its snapshot, which starts the group's log there, its entries and its hard
    /// state.
    fn rewrite(&mut self) -> Result<()> {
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
        let len = bytes.len() as u64;
        bytes.resize(bytes.len() + RESERVE, 0);
        let new = self.path.with_extension("rewriting");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .truncate(true)
            .create(true)
            .open(&new)?;
        let mut file = Locked::new(file)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&new, &self.path)?;
        // A renamed file survives a machine crash only once its directory entry is on disk too.
        sync_dir(&self.path)?;
        self.file = file;
        self.len = len;
        self.reserved = bytes.len() as u64;
        Ok(())
    }

    /// Fail-stop: if a change fails, memory may no longer match the file, so the journal refuses
    /// everything until opened again.
    fn change<T>(&mut self, change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        self.stopped = true;
        let value = change(self)?;
        self.stopped = false;
        Ok(value)
    }
}

/// A missing journal alongside old stores is an incomplete restore or a pre-shared-WAL node.
/// Neither can safely start a new consensus history.
fn check_fresh(path: &Path, standalone: bool) -> Result<()> {
    if path.with_extension("archive").try_exists()?
        || path.with_extension("rewriting").try_exists()?
        || path.with_extension("store").try_exists()?
    {
        return Err(Error::Corrupt(
            "journal: missing beside existing files".into(),
        ));
    }
    if !standalone {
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
    }
    Ok(())
}

fn sync_dir(path: &Path) -> Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    File::open(dir.unwrap_or(Path::new(".")))?.sync_all()?;
    Ok(())
}
