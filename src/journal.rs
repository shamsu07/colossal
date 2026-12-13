//! A node's Raft logs on disk: one file for the logs of all its groups, and an archive of the
//! entries compaction trims.
//!
//! The groups share the file so that one sync makes what all of them wrote durable, as TiKV's
//! raft-engine shares one log among a store's regions (L2-D2). A versioned header binds the file
//! to its stores and topology. Each frame holds a checked length and a checksummed body that
//! names its kind and group and holds a protobuf. An `Entry`
//! replaces the group's entries from its index on, a `HardState` replaces the group's, and a
//! `Snapshot` starts the group's log, after the entries it covers or in place of all of them.
//! Opening discards only an incomplete tail. A checksum failure requires repair.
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

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use prost::Message;
use raft::eraftpb::{ConfState, Entry, EntryType, HardState, Snapshot};

use crate::{Error, Result};

/// A file smaller than this isn't worth the syncs of rewriting.
const MIN_REWRITE: u64 = 64 << 20;

/// Coalesce small appends across partitions without accumulating a whole
/// node's worth of large frames. Never split a frame to meet this target.
const APPEND_TARGET: usize = 64 << 10;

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

const FORMAT: &[u8; 8] = b"COLWAL\0\x02";

/// The kind and the group, before a frame's protobuf.
const HEADER: usize = 9;

pub(crate) struct Journal {
    path: PathBuf,
    file: Locked,
    id: u128,
    header: Vec<u8>,
    /// The file's length.
    len: u64,
    groups: BTreeMap<u64, Group>,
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
    /// Starts the log from a snapshot of what the entries it covers built, which go to the
    /// archive.
    Compact(Snapshot),
    /// Starts the log from a snapshot that a leader sent in place of entries this log lacks or
    /// holds differently.
    Restore(Snapshot),
    /// As Restore, with the peer's state in a durable checkpoint instead of the frame.
    Install(Snapshot),
}

/// Where one group's live frames are.
#[derive(Default)]
struct Group {
    /// The last entry the snapshot covers.
    covered: u64,
    /// Index through which only this group's store holds the agent state, zero after a restore.
    minimum: u64,
    snapshot: Option<Span>,
    /// Entry `covered + 1 + i` is at `entries[i]`.
    entries: Vec<Span>,
    state: Option<Span>,
    /// The archive segment trimmed entries go to, and its length, once a compaction since opening
    /// has started one.
    segment: Option<(File, u64)>,
}

/// Where a frame is in the file.
#[derive(Debug, Clone, Copy)]
struct Span {
    at: u64,
    len: u64,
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
        options.read(true).append(true);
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
            groups,
            header,
        } = parse(&bytes)?;
        if layout != recorded {
            return Err(Error::Corrupt(
                "journal: node, membership or partition layout changed".into(),
            ));
        }
        if len < bytes.len() as u64 {
            file.set_len(len)?;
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
            groups,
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
            Write::Compact(snapshot) => {
                // archive() reads the covered entries back by offset, including
                // any earlier in this batch. It must sync before COMPACT leaves.
                self.append(frames)?;
                let span = self.frame(frames, COMPACT, id, &snapshot);
                let group = self.groups.entry(id).or_default();
                let first = group.covered + 1;
                let index = snapshot.get_metadata().index;
                let trimmed = group.compact(index, span);
                let trimmed = trimmed.expect("the log holds what a snapshot covers");
                self.archive(id, first, &trimmed)?;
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
        self.file.write_all(frames)?;
        self.len += frames.len() as u64;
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

    /// Durably appends the entries in `trimmed`, from index `first` on, to group `id`'s archive.
    fn archive(&mut self, id: u64, first: u64, trimmed: &[Span]) -> Result<()> {
        if trimmed.is_empty() {
            return Ok(());
        }
        let mut frames = Vec::new();
        for &span in trimmed {
            let frame = read_span(&self.file, span)?;
            let body = next_frame(&mut frame.as_slice())?
                .ok_or_else(|| Error::Corrupt("journal: a live frame changed".into()))?;
            push_frame(&mut frames, &body[HEADER..]);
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
        if let (Some(sample), Some(start)) = (&mut self.sample, start) {
            let elapsed = start.elapsed();
            sample.syncs += 1;
            sample.sync += elapsed;
            sample.longest = sample.longest.max(elapsed);
        }
        Ok(())
    }

    fn sync_or_rewrite(&mut self) -> Result<()> {
        if self.len >= MIN_REWRITE {
            let spans = self.groups.values().flat_map(Group::spans);
            let live: u64 = spans.map(|span| span.len).sum();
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
        self.len = bytes.len() as u64;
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

impl Group {
    /// Places entry `index`, which replaces any from there on. Fails if the log has no place for
    /// it.
    fn entry(&mut self, index: u64, span: Span) -> Result<()> {
        let kept = index.checked_sub(self.covered + 1);
        let kept = kept.and_then(|kept| usize::try_from(kept).ok());
        let kept = kept
            .filter(|&kept| kept <= self.entries.len())
            .ok_or_else(|| Error::Corrupt(format!("journal: entry {index} out of place")))?;
        self.entries.truncate(kept);
        self.entries.push(span);
        Ok(())
    }

    /// Starts the log from a snapshot through entry `index`, and returns where the entries it
    /// covers were. Fails if the log doesn't hold them.
    fn compact(&mut self, index: u64, span: Span) -> Result<Vec<Span>> {
        let covered = index.checked_sub(self.covered);
        let covered = covered.and_then(|covered| usize::try_from(covered).ok());
        let covered = covered
            .filter(|&covered| covered <= self.entries.len())
            .ok_or_else(|| Error::Corrupt(format!("journal: snapshot {index} out of place")))?;
        self.covered = index;
        self.minimum = index;
        self.snapshot = Some(span);
        Ok(self.entries.drain(..covered).collect())
    }

    /// Starts the log from a snapshot through entry `index`, in place of every entry.
    fn restore(&mut self, index: u64, span: Span) {
        self.covered = index;
        self.minimum = 0;
        self.snapshot = Some(span);
        self.entries.clear();
    }

    fn spans(&self) -> impl Iterator<Item = &Span> {
        self.snapshot.iter().chain(&self.entries).chain(&self.state)
    }
}

/// A stopped node held exclusively for copying. Inspection never creates or repairs a file.
pub(crate) struct Inspection {
    lock: Locked,
    pub(crate) id: u128,
    pub(crate) partitions: u64,
    groups: BTreeMap<u64, Group>,
}

impl Inspection {
    pub(crate) fn open(
        path: &Path,
        max_depth: u8,
        check: impl Fn(&[u8]) -> Result<()>,
    ) -> Result<Self> {
        let lock = Locked::at(File::open(path)?, path)?;
        let bytes = fs::read(path)?;
        let parsed = parse(&bytes)?;
        if parsed.len != bytes.len() as u64 {
            return Err(Error::Corrupt(
                "journal: incomplete tail, reopen before backup".into(),
            ));
        }
        let layout = parsed.layout;
        if layout[1..10] != [0; 9] || layout[0] > max_depth {
            return Err(Error::Unsupported("non-node backups"));
        }
        let (owner, nodes) = layout[10..].split_first_chunk::<8>().ok_or_else(short)?;
        let members = nodes.as_chunks::<8>().0;
        if !members.contains(owner)
            || members[0] == [0; 8]
            || !members
                .iter()
                .copied()
                .map(u64::from_le_bytes)
                .is_sorted_by(|a, b| a < b)
        {
            return Err(Error::Corrupt("journal: invalid node".into()));
        }
        let partitions = 1 << layout[0];
        let mut groups = BTreeMap::new();
        for (group, (saved, spans)) in parsed.groups {
            if group >= partitions {
                return Err(Error::WrongPartition);
            }
            check(&saved.snapshot.data)?;
            for entry in saved.entries {
                check(&entry.data)?;
            }
            groups.insert(group, spans);
        }
        Ok(Self {
            lock,
            id: parsed.id,
            partitions,
            groups,
        })
    }

    /// The required checkpoint range and the last index trimmed into the archive.
    pub(crate) fn bounds(&self, group: u64) -> (u64, u64, u64) {
        self.groups.get(&group).map_or((0, 0, 0), |group| {
            (
                group.minimum,
                group.covered + group.entries.len() as u64,
                group.covered,
            )
        })
    }

    /// A crash can leave a whole or partial append ahead of the durable compaction.
    /// A later segment starts again at the first index the WAL still owned after
    /// that crash. Every surplus byte must match the next segment or the live WAL.
    pub(crate) fn check_archive(
        &self,
        group: u64,
        segments: &BTreeMap<u64, PathBuf>,
        check: impl Fn(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let (_, last, covered) = self.bounds(group);
        let mut segments = segments.iter().peekable();
        let mut next = 1;
        let mut surplus = Vec::new();
        let invalid =
            || Error::Corrupt(format!("archive: incomplete or conflicting group {group}"));
        while let Some((&start, path)) = segments.next() {
            let end = segments.peek().map_or(covered + 1, |&(&index, _)| index);
            if start != next || start > last || end > covered + 1 {
                return Err(invalid());
            }
            let bytes = fs::read(path)?;
            let common = bytes.len().min(surplus.len());
            if bytes[..common] != surplus[..common] {
                return Err(invalid());
            }
            let mut rest = bytes.as_slice();
            while next < end {
                let body = next_frame(&mut rest)?.ok_or_else(invalid)?;
                let entry: Entry = decode(body)?;
                if entry.index != next {
                    return Err(invalid());
                }
                check(&entry.data)?;
                next += 1;
            }
            // Multiple crashes can leave a suffix reaching across several segments.
            let consumed = bytes.len() - rest.len();
            if bytes.len() > surplus.len() {
                surplus = bytes;
            }
            surplus.drain(..consumed);
        }
        if next != covered + 1 {
            return Err(invalid());
        }
        let mut rest = surplus.as_slice();
        let entries = self.groups.get(&group).into_iter().flat_map(|g| &g.entries);
        for &span in entries {
            if rest.is_empty() {
                break;
            }
            let frame = read_span(&self.lock, span)?;
            let body = next_frame(&mut frame.as_slice())?.ok_or_else(invalid)?;
            let mut expected = Vec::new();
            push_frame(&mut expected, &body[HEADER..]);
            let common = expected.len().min(rest.len());
            if rest[..common] != expected[..common] {
                return Err(invalid());
            }
            rest = &rest[common..];
        }
        if !rest.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }
}

/// Import only a complete, small, single-voter history. Only a compacted snapshot
/// carries the old membership. The old store and snapshot cannot establish the
/// current retry digests or code bindings, so neither supplies any records.
pub(crate) fn legacy_single(
    path: &Path,
    node: u64,
    segments: &BTreeMap<u64, PathBuf>,
) -> Result<(Vec<Entry>, HardState)> {
    let invalid =
        || Error::Corrupt("legacy journal: incomplete history or inconsistent term".into());
    let mut budget = 64 << 20;
    let mut read = |path: &Path| -> Result<Vec<u8>> {
        let len = fs::metadata(path)?.len();
        if len > budget {
            return Err(Error::Unsupported("legacy partitions over 64 MiB"));
        }
        budget -= len;
        Ok(fs::read(path)?)
    };
    let log = read(path)?;
    let mut tail = log.as_slice();
    let snapshot: Snapshot = decode(legacy_frame(&mut tail)?)?;
    let meta = snapshot.get_metadata();
    if meta.index == 0 || meta.conf_state != Some(ConfState::from((vec![node], vec![]))) {
        return Err(Error::Unsupported(
            "legacy partitions without a matching single-voter snapshot",
        ));
    }
    let state: HardState = decode(&read(&path.with_extension("state"))?)?;
    if state.vote != node || state.term == u64::MAX {
        return Err(invalid());
    }
    let mut entries = Vec::new();
    let mut term = 0;
    for (&start, segment) in segments {
        if start != entries.len() as u64 + 1 {
            return Err(invalid());
        }
        let bytes = read(segment)?;
        legacy_entries(&bytes, &mut entries, &mut term)?;
    }
    if entries.len() as u64 != meta.index || term != meta.term {
        return Err(invalid());
    }
    legacy_entries(tail, &mut entries, &mut term)?;
    if state.term < term || state.commit > entries.len() as u64 {
        return Err(invalid());
    }
    Ok((entries, state))
}

fn legacy_entries(mut bytes: &[u8], entries: &mut Vec<Entry>, term: &mut u64) -> Result<()> {
    while !bytes.is_empty() {
        let entry: Entry = decode(legacy_frame(&mut bytes)?)?;
        if entry.index != entries.len() as u64 + 1
            || entry.term == 0
            || entry.term < *term
            || entry.entry_type != EntryType::EntryNormal as i32
        {
            return Err(Error::Corrupt("legacy journal: invalid entry".into()));
        }
        if entries.len() >= 100_000 {
            return Err(Error::Unsupported("legacy partitions over 100,000 entries"));
        }
        *term = entry.term;
        entries.push(entry);
    }
    Ok(())
}

fn legacy_frame<'a>(rest: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (crc, bytes) = rest.split_first_chunk().ok_or_else(short)?;
    let (len, bytes) = bytes.split_first_chunk().ok_or_else(short)?;
    let length = usize::try_from(u64::from_le_bytes(*len)).map_err(io::Error::other)?;
    let (body, tail) = bytes.split_at_checked(length).ok_or_else(short)?;
    if checksum(*len, body) != u32::from_le_bytes(*crc) {
        return Err(Error::Corrupt(
            "legacy journal: invalid frame checksum".into(),
        ));
    }
    *rest = tail;
    Ok(body)
}

/// The last known commit can lag the tail when a replica has not persisted a commit-only update.
pub(crate) struct History {
    pub(crate) gap: Option<u64>,
    pub(crate) committed: u64,
    pub(crate) last: u64,
}

/// Calls `visit` with each entry the history of group `id` in the journal at `path` holds, oldest
/// first: those its archive holds, then those after its snapshot. Writes nothing, so it can read
/// a stopped node's journal, or a copy. The log may end in entries that never committed.
///
/// Returns the first entry missing, if the history has a gap, as it does where the node took a
/// leader's snapshot in place of entries it lacked. Nothing after a gap is visited.
pub(crate) fn history(
    path: &Path,
    depth: u8,
    id: u64,
    mut visit: impl FnMut(Entry) -> Result<()>,
) -> Result<History> {
    let bytes = fs::read(path)?;
    let mut journal = parse(&bytes)?;
    if journal.len != bytes.len() as u64 {
        return Err(Error::Corrupt(
            "journal: incomplete tail, reopen before replay".into(),
        ));
    }
    if journal.layout[0] != depth
        || (depth < 64 && id >= 1 << depth)
        || (journal.layout[1] == 1 && journal.layout[2..10] != id.to_le_bytes())
    {
        return Err(Error::WrongPartition);
    }
    let (saved, _) = journal.groups.remove(&id).unwrap_or_default();
    let covered = saved.snapshot.get_metadata().index;
    let last = saved.entries.last().map_or(covered, |entry| entry.index);
    let committed = covered.max(saved.state.commit);
    let report = |gap| History {
        gap,
        committed,
        last,
    };
    let mut segments = Vec::new();
    match fs::read_dir(path.with_extension("archive").join(id.to_string())) {
        Ok(dir) => {
            for segment in dir {
                segments.push(segment?.path());
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    // Their names are zero-padded indexes, so they sort in the order of their entries.
    segments.sort();
    let mut next = 1;
    for segment in segments {
        let bytes = fs::read(segment)?;
        let mut rest = bytes.as_slice();
        while let Some(frame) = next_frame(&mut rest)? {
            // A crash may leave the archive ahead of the compaction. The live log owns that tail.
            if next > covered {
                break;
            }
            if let Some(gap) = take(decode(frame)?, &mut next, &mut visit)? {
                return Ok(report(Some(gap)));
            }
        }
    }
    if covered >= next {
        return Ok(report(Some(next)));
    }
    for entry in saved.entries {
        if let Some(gap) = take(entry, &mut next, &mut visit)? {
            return Ok(report(Some(gap)));
        }
    }
    Ok(report(None))
}

/// Visits `entry` if it is the `next` the history needs, and skips it if the history has it
/// already. Returns `next` if `entry` comes after it, leaving a gap.
fn take(
    entry: Entry,
    next: &mut u64,
    visit: &mut impl FnMut(Entry) -> Result<()>,
) -> Result<Option<u64>> {
    if entry.index > *next {
        return Ok(Some(*next));
    }
    if entry.index == *next {
        *next += 1;
        visit(entry)?;
    }
    Ok(None)
}

/// A journal as its file holds it, excluding any unfinished final frame.
struct Parsed<'a> {
    id: u128,
    layout: &'a [u8],
    header: &'a [u8],
    len: u64,
    groups: BTreeMap<u64, (Saved, Group)>,
}

fn parse(bytes: &[u8]) -> Result<Parsed<'_>> {
    let mut groups: BTreeMap<u64, (Saved, Group)> = BTreeMap::new();
    let mut rest = bytes;
    let metadata = next_frame(&mut rest)?.ok_or_else(short)?;
    let header = &bytes[..bytes.len() - rest.len()];
    let metadata = metadata
        .strip_prefix(FORMAT)
        .ok_or(Error::Unsupported("older journal formats"))?;
    let (id, layout) = metadata.split_first_chunk().ok_or_else(short)?;
    let id = u128::from_le_bytes(*id);
    if layout.len() < 26 || !(layout.len() - 18).is_multiple_of(8) || layout[1] > 1 {
        return Err(short());
    }
    loop {
        let at = (bytes.len() - rest.len()) as u64;
        let Some(body) = next_frame(&mut rest)? else {
            for (saved, group) in groups.values() {
                if saved.state.commit > group.covered + group.entries.len() as u64 {
                    return Err(Error::Corrupt(
                        "journal: commit beyond the last entry".into(),
                    ));
                }
            }
            return Ok(Parsed {
                id,
                layout,
                header,
                len: at,
                groups,
            });
        };
        let span = Span {
            at,
            len: (bytes.len() - rest.len()) as u64 - at,
        };
        let (&kind, body) = body.split_first().ok_or_else(short)?;
        let (id, body) = body.split_first_chunk().ok_or_else(short)?;
        let (saved, group) = groups.entry(u64::from_le_bytes(*id)).or_default();
        match kind {
            ENTRY => {
                let entry: Entry = decode(body)?;
                group.entry(entry.index, span)?;
                saved.entries.truncate(group.entries.len() - 1);
                saved.entries.push(entry);
            }
            STATE => {
                saved.state = decode(body)?;
                group.state = Some(span);
            }
            COMPACT | RESTORE | BASE => {
                let snapshot: Snapshot = decode(body)?;
                let index = snapshot.get_metadata().index;
                if index == u64::MAX {
                    return Err(Error::Corrupt("journal: invalid snapshot index".into()));
                }
                if kind == COMPACT {
                    let covered = group.compact(index, span)?.len();
                    saved.entries.drain(..covered);
                } else {
                    group.restore(index, span);
                    if kind == BASE {
                        group.minimum = index;
                    }
                    saved.entries.clear();
                }
                saved.snapshot = snapshot;
            }
            _ => return Err(Error::Corrupt(format!("journal: frame of kind {kind}"))),
        }
    }
}

fn short() -> Error {
    Error::Corrupt("journal: a frame too short for its header".into())
}

fn decode<M: Message + Default>(body: &[u8]) -> Result<M> {
    M::decode(body).map_err(|err| Error::Corrupt(format!("journal: {err}")))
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

fn read_span(file: &File, span: Span) -> Result<Vec<u8>> {
    let mut frame = vec![0; usize::try_from(span.len).map_err(io::Error::other)?];
    file.read_exact_at(&mut frame, span.at)?;
    Ok(frame)
}

fn sync_dir(path: &Path) -> Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    File::open(dir.unwrap_or(Path::new(".")))?.sync_all()?;
    Ok(())
}

fn push_frame(out: &mut Vec<u8>, body: &[u8]) {
    encode_frame(out, body.len(), |out| out.extend_from_slice(body));
}

/// Encode directly into the batch, then checksum the contiguous length and body.
fn encode_frame(out: &mut Vec<u8>, size: usize, encode: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.reserve(16 + size);
    out.extend([0; 16]);
    encode(out);
    let frame = &mut out[start..];
    debug_assert_eq!(frame.len(), 16 + size);
    let len = (size as u64).to_le_bytes();
    frame[..4].copy_from_slice(&crc32fast::hash(&len).to_le_bytes());
    frame[8..16].copy_from_slice(&len);
    let crc = crc32fast::hash(&frame[8..]);
    frame[4..8].copy_from_slice(&crc.to_le_bytes());
}

/// A length damaged in the middle must never be mistaken for an unfinished last frame.
fn next_frame<'a>(rest: &mut &'a [u8]) -> Result<Option<&'a [u8]>> {
    let Some((header, after_len)) = rest.split_first_chunk::<16>() else {
        return Ok(None);
    };
    let (guard, header) = header.split_first_chunk::<4>().expect("16 byte header");
    let (crc, header) = header.split_first_chunk::<4>().expect("12 bytes remain");
    let len: &[u8; 8] = header.try_into().expect("8 bytes remain");
    if crc32fast::hash(len) != u32::from_le_bytes(*guard) {
        if rest.iter().all(|&byte| byte == 0) {
            return Ok(None);
        }
        return Err(Error::Corrupt(
            "journal: invalid frame length checksum".into(),
        ));
    }
    let size = usize::try_from(u64::from_le_bytes(*len)).map_err(io::Error::other)?;
    let Some(body) = after_len.get(..size) else {
        return Ok(None);
    };
    if checksum(*len, body) != u32::from_le_bytes(*crc) {
        return Err(Error::Corrupt("journal: invalid frame checksum".into()));
    }
    *rest = &after_len[body.len()..];
    Ok(Some(body))
}

fn checksum(len: [u8; 8], body: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&len);
    hasher.update(body);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use raft::eraftpb::SnapshotMetadata;

    use super::*;

    fn entry(index: u64, term: u64) -> Entry {
        Entry {
            index,
            term,
            data: format!("entry {index} of term {term}").into_bytes(),
            ..Entry::default()
        }
    }

    fn entries(range: std::ops::RangeInclusive<u64>, term: u64) -> Write {
        Write::Entries(range.map(|index| entry(index, term)).collect())
    }

    fn snapshot(index: u64) -> Snapshot {
        Snapshot {
            data: format!("the state through entry {index}").into_bytes(),
            metadata: Some(SnapshotMetadata {
                index,
                term: 1,
                ..SnapshotMetadata::default()
            }),
        }
    }

    fn open(path: &Path) -> Journal {
        Journal::open(path).unwrap().0
    }

    /// What the journal at `path` holds of group `id`.
    fn saved(path: &Path, id: u64) -> Saved {
        parse(&fs::read(path).unwrap())
            .unwrap()
            .groups
            .remove(&id)
            .unwrap_or_default()
            .0
    }

    /// The indexes of the entries in group 0's history, and where it has a gap.
    fn indexes(path: &Path) -> (Vec<u64>, Option<u64>) {
        let mut indexes = Vec::new();
        let gap = history(path, 3, 0, |entry| {
            indexes.push(entry.index);
            Ok(())
        })
        .unwrap()
        .gap;
        (indexes, gap)
    }

    #[test]
    fn wal_v2_keeps_its_layout_across_rewrites() {
        // An independent fixture. Voter 7, journal 123 and a committed no-op at term 3.
        const V2: &[u8] = &[
            0x69, 0x8b, 0xca, 0xa2, 0x0f, 0x4a, 0xc7, 0x23, 0x32, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x43, 0x4f, 0x4c, 0x57, 0x41, 0x4c, 0x00, 0x02, 0x7b, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xb8, 0xca, 0x27, 0xfe,
            0xd1, 0x0a, 0x96, 0x4e, 0x0d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x03, 0x18, 0x01, 0xc5, 0xcd, 0x02,
            0xbc, 0x4c, 0x35, 0xe2, 0xb6, 0x0f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0x03, 0x10, 0x07, 0x18, 0x01,
        ];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        fs::write(&path, V2).unwrap();
        let (mut journal, groups) = Journal::open_node(&path, 7, 0, &[7]).unwrap();
        assert_eq!(journal.id(), 123);
        assert_eq!(groups[&0].state.commit, 1);
        assert_eq!(groups[&0].entries[0].term, 3);
        let mut encoded = journal.header.clone();
        journal.frame(&mut encoded, ENTRY, 0, &groups[&0].entries[0]);
        journal.frame(&mut encoded, STATE, 0, &groups[&0].state);
        assert_eq!(encoded, V2);
        journal.rewrite().unwrap();
        drop(journal);
        assert_eq!(fs::read(&path).unwrap(), V2);

        let mut header = V2[16..66].to_vec();
        header[7] = 3;
        let mut future = Vec::new();
        push_frame(&mut future, &header);
        fs::write(&path, &future).unwrap();
        assert!(matches!(
            Journal::open_node(&path, 7, 0, &[7]),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), future);
    }

    #[test]
    fn groups_come_back_apart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        let state = HardState {
            term: 3,
            vote: 2,
            commit: 1,
        };
        journal.write(0, vec![entries(1..=2, 1)]).unwrap();
        journal.write(7, vec![entries(1..=1, 2)]).unwrap();
        journal.write(0, vec![Write::State(state.clone())]).unwrap();
        journal.write(7, vec![entries(2..=2, 2)]).unwrap();
        journal.sync().unwrap();
        drop(journal);

        let (_, saved) = Journal::open(&path).unwrap();
        assert_eq!(saved.keys().collect::<Vec<_>>(), [&0, &7]);
        assert_eq!(saved[&0].entries, [entry(1, 1), entry(2, 1)]);
        assert_eq!(saved[&0].state, state);
        assert_eq!(saved[&7].entries, [entry(1, 2), entry(2, 2)]);
        assert_eq!(saved[&7].state, HardState::default());
    }

    #[test]
    fn shared_appends_keep_offsets_across_flushes_and_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal.sample = Some(JournalSample::default());
        let mut large = entry(2, 2);
        large.data = vec![7; APPEND_TARGET + 1];
        journal
            .write_batch([
                (0, vec![entries(1..=2, 1)]),
                (7, vec![entries(1..=1, 2)]),
                // Archive reads entries in the still-buffered prefix.
                (0, vec![Write::Compact(snapshot(1)), entries(3..=3, 1)]),
                (7, vec![Write::Entries(vec![large.clone(), entry(3, 2)])]),
                (0, vec![entries(4..=4, 1)]),
            ])
            .unwrap();
        journal.sync().unwrap();
        let sample = journal.sample.as_ref().unwrap();
        assert_eq!(
            (sample.appends, sample.compactions, sample.syncs),
            (3, 1, 1)
        );
        assert_eq!(sample.bytes, journal.len - journal.header.len() as u64);
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4], None));
        journal.rewrite().unwrap();
        drop(journal);
        let (_, saved) = Journal::open(&path).unwrap();
        assert_eq!(saved[&0].snapshot, snapshot(1));
        assert_eq!(saved[&0].entries, [entry(2, 1), entry(3, 1), entry(4, 1)]);
        assert_eq!(saved[&7].entries, [entry(1, 2), large, entry(3, 2)]);
    }

    #[test]
    fn a_torn_shared_append_recovers_only_complete_frames() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        let state = HardState {
            term: 2,
            vote: 1,
            commit: 1,
        };
        journal
            .write_batch([
                (0, vec![entries(1..=1, 1)]),
                (7, vec![entries(1..=1, 2), Write::State(state)]),
            ])
            .unwrap();
        journal.file.set_len(journal.len - 1).unwrap();
        drop(journal);
        let (_, saved) = Journal::open(&path).unwrap();
        assert_eq!(saved[&0].entries, [entry(1, 1)]);
        assert_eq!(saved[&7].entries, [entry(1, 2)]);
        assert_eq!(saved[&7].state, HardState::default());
    }

    #[test]
    fn a_checksum_failure_preserves_the_file_for_repair() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        let start = journal.header.len();
        journal.write(0, vec![entries(1..=2, 1)]).unwrap();
        journal.write(7, vec![entries(1..=1, 2)]).unwrap();
        journal.sync().unwrap();
        drop(journal);
        let bytes = fs::read(&path).unwrap();
        // The header, length guard, CRC, length (including its most significant byte), body,
        // and final frame must all fail closed.
        for offset in [
            16,
            start,
            start + 4,
            start + 15,
            start + 16,
            bytes.len() - 1,
        ] {
            let mut damaged = bytes.clone();
            damaged[offset] ^= 1;
            fs::write(&path, &damaged).unwrap();
            assert!(
                matches!(Journal::open(&path), Err(Error::Corrupt(_))),
                "{offset}"
            );
            assert_eq!(fs::read(&path).unwrap(), damaged);
            assert!(history(&path, 3, 0, |_| Ok(())).is_err());
        }
    }

    #[test]
    fn a_missing_log_cannot_reset_existing_state() {
        for previous in [
            "partition-0",
            "partition-0.store",
            ".colossal-abcd-0.ready",
            ".colossal-abcd-0.receiving",
            "journal.archive",
            "journal.store",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal");
            fs::write(dir.path().join(previous), b"old state").unwrap();
            assert!(history(&path, 3, 0, |_| Ok(())).is_err());
            assert!(matches!(Journal::open(&path), Err(Error::Corrupt(_))));
            assert!(!path.exists());
        }
    }

    #[test]
    fn the_header_binds_the_owner_and_partition_across_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let open = |prefix| Journal::open_partition(&path, 2, 3, prefix, &[1, 2]);
        let mut journal = open(5).unwrap().0;
        let id = journal.id();
        assert!(open(5).is_err(), "only one writer");
        journal.write(5, vec![Write::Restore(snapshot(7))]).unwrap();
        journal.rewrite().unwrap();
        assert!(open(5).is_err(), "new file must stay locked");
        drop(journal);
        assert!(open(6).is_err());
        assert!(Journal::open_node(&path, 2, 3, &[1, 2]).is_err());
        assert!(Journal::open_partition(&path, 2, 4, 5, &[1, 2]).is_err());
        assert!(Journal::open_partition(&path, 2, 3, 5, &[2]).is_err());
        assert!(Journal::open_partition(&path, 1, 3, 5, &[1, 2]).is_err());
        assert!(history(&path, 3, 6, |_| Ok(())).is_err());
        let (journal, _) = Journal::open_partition(&path, 2, 3, 5, &[2, 1]).unwrap();
        assert_eq!(journal.id(), id);
        assert_eq!(
            journal.store_range(5),
            (0, 7),
            "a peer snapshot includes state"
        );
    }

    #[test]
    fn a_streamed_checkpoint_is_required_before_and_after_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal.write(0, vec![Write::Install(snapshot(9))]).unwrap();
        journal.sync().unwrap();
        assert_eq!(journal.store_range(0), (9, 9));
        drop(journal);
        let mut journal = open(&path);
        assert_eq!(journal.store_range(0), (9, 9));
        journal.rewrite().unwrap();
        drop(journal);
        assert_eq!(open(&path).store_range(0), (9, 9));
    }

    #[test]
    fn history_separates_the_last_commit_from_the_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        let state = HardState {
            term: 1,
            vote: 1,
            commit: 1,
        };
        journal
            .write(0, vec![entries(1..=2, 1), Write::State(state)])
            .unwrap();
        journal.sync().unwrap();
        drop(journal);
        let report = history(&path, 3, 0, |_| Ok(())).unwrap();
        assert_eq!((report.committed, report.last, report.gap), (1, 2, None));
    }

    #[test]
    fn damaged_tail_is_dropped() {
        // A process crash leaves part of a frame; a machine crash can leave zeros.
        let mut frame = Vec::new();
        push_frame(&mut frame, &[ENTRY; 20]);
        for tail in [&frame[..10], &[0; 16]] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal");
            let mut journal = open(&path);
            journal.write(0, vec![entries(1..=1, 1)]).unwrap();
            journal.file.write_all(tail).unwrap();
            drop(journal);

            let mut journal = open(&path);
            assert_eq!(saved(&path, 0).entries, [entry(1, 1)]);
            journal.write(0, vec![entries(2..=2, 1)]).unwrap();
            assert_eq!(saved(&path, 0).entries, [entry(1, 1), entry(2, 1)]);
        }
    }

    #[test]
    fn an_entry_is_all_or_nothing() {
        // A crash while an entry is written must not keep its first part.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal.write(0, vec![entries(1..=1, 1)]).unwrap();
        journal.file.set_len(journal.len - 1).unwrap();

        assert!(saved(&path, 0).entries.is_empty());
    }

    #[test]
    fn overwritten_entries_stay_gone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal.write(0, vec![entries(1..=3, 1)]).unwrap();
        journal.write(0, vec![entries(2..=2, 2)]).unwrap();

        assert_eq!(saved(&path, 0).entries, [entry(1, 1), entry(2, 2)]);
        assert_eq!(indexes(&path), (vec![1, 2], None));
    }

    #[test]
    fn a_reopen_ignores_a_lingering_duplicate_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (journal, _) = Journal::open(&path).unwrap();
        let descriptor = journal.file.try_clone().unwrap();
        assert!(Journal::open(&path).is_err());
        drop(journal);
        Journal::open(&path).unwrap();
        drop(descriptor);
    }

    #[test]
    fn a_compacted_log_starts_from_its_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal.write(0, vec![entries(1..=5, 1)]).unwrap();
        journal.write(0, vec![Write::Compact(snapshot(3))]).unwrap();
        journal.write(0, vec![entries(5..=6, 2)]).unwrap();

        let Saved {
            snapshot: kept,
            entries,
            ..
        } = saved(&path, 0);
        assert_eq!(kept, snapshot(3));
        assert_eq!(entries, [entry(4, 1), entry(5, 2), entry(6, 2)]);

        // Compacting again, through the last entry, leaves only the snapshot.
        drop(journal);
        let mut journal = open(&path);
        journal.write(0, vec![Write::Compact(snapshot(6))]).unwrap();
        let saved = saved(&path, 0);
        assert_eq!((saved.snapshot, saved.entries), (snapshot(6), Vec::new()));
    }

    #[test]
    fn a_restored_snapshot_replaces_the_whole_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal.write(0, vec![entries(1..=2, 1)]).unwrap();
        journal.write(0, vec![Write::Restore(snapshot(9))]).unwrap();
        let saved_now = saved(&path, 0);
        assert_eq!(
            (saved_now.snapshot, saved_now.entries),
            (snapshot(9), Vec::new())
        );
        journal.write(0, vec![entries(10..=10, 2)]).unwrap();

        let saved = saved(&path, 0);
        assert_eq!(
            (saved.snapshot, saved.entries),
            (snapshot(9), vec![entry(10, 2)])
        );
    }

    #[test]
    fn compacting_archives_what_it_trims() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal.write(0, vec![entries(1..=5, 1)]).unwrap();
        journal.write(3, vec![entries(1..=2, 1)]).unwrap();
        journal.write(0, vec![Write::Compact(snapshot(2))]).unwrap();
        journal.write(0, vec![Write::Compact(snapshot(3))]).unwrap();
        journal.write(3, vec![Write::Compact(snapshot(2))]).unwrap();
        // A full segment is followed by a new one.
        journal
            .groups
            .get_mut(&0)
            .unwrap()
            .segment
            .as_mut()
            .unwrap()
            .1 = SEGMENT;
        journal.write(0, vec![Write::Compact(snapshot(4))]).unwrap();
        let archive = path.with_extension("archive");
        assert_eq!(fs::read_dir(archive.join("0")).unwrap().count(), 2);
        assert_eq!(fs::read_dir(archive.join("3")).unwrap().count(), 1);
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

        // A crash leaves half a frame at the end of the segment, and the next opening starts
        // another.
        let segment = archive.join("0").join(format!("{:020}", 4));
        OpenOptions::new()
            .append(true)
            .open(&segment)
            .unwrap()
            .write_all(&[7; 10])
            .unwrap();
        drop(journal);
        let mut journal = open(&path);
        journal.write(0, vec![entries(6..=6, 1)]).unwrap();
        journal.write(0, vec![Write::Compact(snapshot(5))]).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5, 6], None));
    }

    #[test]
    fn interrupted_archive_appends_must_match_the_remaining_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal.write(0, vec![entries(1..=5, 1)]).unwrap();
        journal.write(0, vec![Write::Compact(snapshot(2))]).unwrap();
        // Entries 3 and 4 reached the segment before their compaction reached the WAL.
        let spans = journal.groups[&0].entries[..2].to_vec();
        journal.archive(0, 3, &spans).unwrap();
        drop(journal);
        let segment = path
            .with_extension("archive")
            .join("0")
            .join(format!("{:020}", 1));
        let files = BTreeMap::from([(1, segment.clone())]);
        let check = || Inspection::open(&path, 3, |_| Ok(()))?.check_archive(0, &files, |_| Ok(()));
        let mut bytes = fs::read(&segment).unwrap();
        check().unwrap();
        bytes.pop(); // Torn frame at the end of the extra append.
        fs::write(&segment, &bytes).unwrap();
        check().unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&segment, &bytes).unwrap();
        assert!(check().is_err(), "stray bytes disagree with the live log");
        let mut conflict = Vec::new();
        for i in 1..=3 {
            let term = if i == 3 { 2 } else { 1 };
            push_frame(&mut conflict, &entry(i, term).encode_to_vec());
        }
        fs::write(&segment, conflict).unwrap();
        assert!(
            check().is_err(),
            "a valid checksum cannot excuse a different entry"
        );
        fs::write(&segment, &bytes[..16]).unwrap();
        assert!(check().is_err(), "the required prefix is missing");
    }

    #[test]
    fn a_history_takes_each_entry_once_and_stops_at_a_gap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal.write(0, vec![entries(1..=5, 1)]).unwrap();
        // A crash while archiving, before the log recorded the compaction, leaves part of the last
        // frame.
        let spans = journal.groups[&0].entries[..3].to_vec();
        journal.archive(0, 1, &spans).unwrap();
        let segment = path
            .with_extension("archive")
            .join("0")
            .join(format!("{:020}", 1));
        let file = OpenOptions::new().write(true).open(&segment).unwrap();
        file.set_len(file.metadata().unwrap().len() - 1).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

        drop(journal);
        let mut journal = open(&path);
        journal.write(0, vec![Write::Compact(snapshot(4))]).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

        // A leader's snapshot in place of entries 5 to 9.
        journal.write(0, vec![Write::Restore(snapshot(9))]).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4], Some(5)));
        journal.write(0, vec![entries(10..=10, 2)]).unwrap();
        journal
            .write(0, vec![Write::Compact(snapshot(10))])
            .unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4], Some(5)));
    }

    #[test]
    fn a_rewrite_keeps_what_is_live() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        let state = HardState {
            term: 2,
            ..HardState::default()
        };
        journal.write(0, vec![entries(1..=4, 1)]).unwrap();
        journal.write(5, vec![entries(1..=3, 1)]).unwrap();
        journal.write(0, vec![Write::Compact(snapshot(2))]).unwrap();
        journal.write(5, vec![entries(2..=2, 2)]).unwrap();
        journal.write(5, vec![Write::State(state.clone())]).unwrap();
        journal.write(5, vec![Write::State(state.clone())]).unwrap();
        let before = journal.len;
        journal.rewrite().unwrap();
        assert!(journal.len < before);

        // What comes after a rewrite goes after the live frames.
        journal.write(0, vec![entries(5..=5, 1)]).unwrap();
        let id = journal.id();
        drop(journal);
        let (journal, saved) = Journal::open(&path).unwrap();
        assert_eq!(journal.id(), id);
        assert_eq!(journal.store_range(0), (2, 5));
        assert_eq!(saved[&0].snapshot, snapshot(2));
        assert_eq!(saved[&0].entries, [entry(3, 1), entry(4, 1), entry(5, 1)]);
        assert_eq!(saved[&5].entries, [entry(1, 1), entry(2, 2)]);
        assert_eq!(saved[&5].state, state);
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));
    }

    #[test]
    fn a_sync_rewrites_a_file_that_is_mostly_dead() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        let big = Entry {
            index: 1,
            data: vec![0; 1 << 20],
            ..Entry::default()
        };
        for _ in 0..33 {
            journal
                .write(0, vec![Write::Entries(vec![big.clone()])])
                .unwrap();
        }
        journal.sync().unwrap();
        assert!(journal.len > 32 << 20, "half a minimum stays");
        for _ in 0..32 {
            journal
                .write(0, vec![Write::Entries(vec![big.clone()])])
                .unwrap();
        }
        journal.sync().unwrap();
        assert!(journal.len < 2 << 20);
        assert_eq!(saved(&path, 0).entries, [big]);
    }

    #[test]
    fn a_journal_that_failed_to_write_stops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        // The archive can't be made where a file is in the way.
        fs::write(path.with_extension("archive"), b"").unwrap();
        let compact = || vec![Write::Compact(snapshot(1))];
        let batch = [
            (0, vec![entries(1..=2, 1)]),
            (0, compact()),
            (7, vec![entries(1..=1, 1)]),
        ];
        assert!(matches!(journal.write_batch(batch), Err(Error::Io(_))));
        assert_eq!(saved(&path, 0).entries, [entry(1, 1), entry(2, 1)]);
        assert_eq!(saved(&path, 0).snapshot, Snapshot::default());
        assert!(saved(&path, 7).entries.is_empty());
        assert!(matches!(journal.write(0, compact()), Err(Error::Stopped)));
        assert!(matches!(journal.sync(), Err(Error::Stopped)));
    }
}
