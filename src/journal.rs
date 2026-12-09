//! A node's Raft log and hard state on disk, and an archive of the entries compaction trims.
//!
//! The log is a file of frames: a CRC-32, a length, and a protobuf body. The first frame is the
//! `Snapshot` the log starts from, empty until the log is first compacted, and the rest are the
//! `Entry`s after it. Appends are synced before they return, so a crash can only damage the
//! unacknowledged tail, and opening drops everything from the first bad frame. Compacting writes a
//! new file and renames it over the old one, so a crash leaves one or the other whole. The hard
//! state is a separate file, replaced whole.
//!
//! Compacting first appends the entries it trims to the archive, so that the log's whole history
//! stays on disk for replay (L2-D5, L7-D1). The archive is a directory beside the log of segments:
//! files of frames, each named by the index of its first entry. A segment is synced before the log
//! drops what it holds. Each opening starts a new segment, as does a segment that has grown past
//! 64 MiB, so the only damage a segment can have is a tail its last append didn't finish, whose
//! entries the log still holds.
//!
//! After a failed write, memory may not match the files: reopen before using the journal again.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use prost::Message as _;
use raft::eraftpb::{Entry, HardState, Snapshot};

use crate::{Error, Result};

/// Compacting a log smaller than this would cost more in syncs than it saves.
const MIN_COMPACTION: u64 = 64 << 10;

/// A segment of the archive that has grown past this is followed by a new one, so that a reader
/// holds one segment at a time. etcd cuts its log into files of 64 MB.
const SEGMENT: u64 = 64 << 20;

pub(crate) struct Journal {
    path: PathBuf,
    file: File,
    state_path: PathBuf,
    /// The last entry the snapshot covers.
    snapshot: u64,
    /// File offset where the snapshot's frame ends and the entries start.
    start: u64,
    /// File offset where each entry ends: entry `snapshot + i` ends at `ends[i - 1]`.
    ends: Vec<u64>,
    /// The term and vote on disk.
    saved: (u64, u64),
    /// The directory of the archive's segments.
    archive: PathBuf,
    /// The segment trimmed entries go to, and its length, once a compaction since opening has
    /// started one.
    segment: Option<(File, u64)>,
}

impl Journal {
    /// Opens or creates the journal at `path`, returning the snapshot, the entries after it and
    /// the hard state it holds.
    pub(crate) fn open(path: &Path) -> Result<(Self, Snapshot, Vec<Entry>, HardState)> {
        let Parsed {
            snapshot,
            entries,
            start,
            ends,
        } = parse(&read(path)?)?;
        let state_path = path.with_extension("state");
        let state = HardState::decode(read(&state_path)?.as_slice())
            .map_err(|err| Error::Corrupt(format!("hard state: {err}")))?;
        let (file, start) = if snapshot.is_some() {
            let file = OpenOptions::new().read(true).append(true).open(path)?;
            file.set_len(ends.last().copied().unwrap_or(start))?;
            (file, start)
        } else {
            replace(path, &Snapshot::default(), &[])?
        };
        let snapshot = snapshot.unwrap_or_default();
        let journal = Self {
            path: path.to_path_buf(),
            file,
            state_path,
            snapshot: snapshot.get_metadata().index,
            start,
            ends,
            saved: (state.term, state.vote),
            archive: path.with_extension("archive"),
            segment: None,
        };
        Ok((journal, snapshot, entries, state))
    }

    /// Durably appends `entries`, replacing any from the first one's index on.
    pub(crate) fn append(&mut self, entries: &[Entry]) -> Result<()> {
        let Some(first) = entries.first() else {
            return Ok(());
        };
        let kept = first.index.checked_sub(self.snapshot + 1);
        let kept = kept.and_then(|kept| usize::try_from(kept).ok());
        let kept = kept
            .filter(|&kept| kept <= self.ends.len())
            .expect("raft-rs appends after the snapshot, with no gap");
        self.ends.truncate(kept);
        let start = self.end();
        self.file.set_len(start)?;

        let mut frames = Vec::new();
        let mut ends = Vec::new();
        for entry in entries {
            push_frame(&mut frames, &entry.encode_to_vec());
            ends.push(start + frames.len() as u64);
        }
        self.file.write_all(&frames)?;
        self.file.sync_data()?;
        self.ends.extend(ends);
        Ok(())
    }

    /// Durably replaces the entries through `snapshot`'s index, which the log holds, with it.
    pub(crate) fn compact(&mut self, snapshot: &Snapshot) -> Result<()> {
        let covered = snapshot.get_metadata().index - self.snapshot;
        let covered = usize::try_from(covered).expect("the log holds what a snapshot covers");
        self.archive(covered)?;
        self.rewrite(snapshot, covered)
    }

    /// Durably appends the first `count` entries to the archive.
    fn archive(&mut self, count: usize) -> Result<()> {
        let end = self.ends[..count].last().copied().unwrap_or(self.start);
        let mut frames = vec![0; usize::try_from(end - self.start).map_err(io::Error::other)?];
        if frames.is_empty() {
            return Ok(());
        }
        self.file.seek(SeekFrom::Start(self.start))?;
        self.file.read_exact(&mut frames)?;
        if self.segment.as_ref().is_none_or(|(_, len)| *len >= SEGMENT) {
            fs::create_dir_all(&self.archive)?;
            sync_dir(&self.archive)?;
            // A segment of the same name holds only an append the log was never trimmed behind,
            // or the log would start after it.
            let path = self.archive.join(format!("{:020}", self.snapshot + 1));
            self.segment = Some((File::create(&path)?, 0));
            sync_dir(&path)?;
        }
        let (segment, len) = self.segment.as_mut().expect("a segment is open");
        segment.write_all(&frames)?;
        segment.sync_data()?;
        *len += frames.len() as u64;
        Ok(())
    }

    /// Durably replaces the whole log with `snapshot`, which a leader sent in place of entries
    /// this log lacks or holds differently.
    pub(crate) fn restore(&mut self, snapshot: &Snapshot) -> Result<()> {
        self.rewrite(snapshot, self.ends.len())
    }

    /// Whether the entries have outgrown the snapshot, and `MIN_COMPACTION`. Compacting only then
    /// at most doubles what is written, as Redis rewrites its append-only file once it has
    /// doubled.
    pub(crate) fn wants_compaction(&self) -> bool {
        self.end() - self.start >= self.start.max(MIN_COMPACTION)
    }

    /// Writes `snapshot` and the entries after the first `dropped` to a new file, which takes the
    /// old one's place.
    fn rewrite(&mut self, snapshot: &Snapshot, dropped: usize) -> Result<()> {
        let from = self.ends[..dropped].last().copied().unwrap_or(self.start);
        let mut kept = Vec::new();
        self.file.seek(SeekFrom::Start(from))?;
        self.file.read_to_end(&mut kept)?;
        let (file, start) = replace(&self.path, snapshot, &kept)?;
        let ends = self.ends[dropped..].iter().map(|end| end - from + start);
        self.ends = ends.collect();
        self.file = file;
        self.start = start;
        self.snapshot = snapshot.get_metadata().index;
        Ok(())
    }

    fn end(&self) -> u64 {
        self.ends.last().copied().unwrap_or(self.start)
    }

    /// Saves `state` only if its term or vote changed. A restarted node relearns the commit index
    /// from the leader, so this keeps a sync off every commit.
    pub(crate) fn save_state(&mut self, state: &HardState) -> Result<()> {
        if (state.term, state.vote) == self.saved {
            return Ok(());
        }
        let new = self.state_path.with_extension("state-new");
        let mut file = File::create(&new)?;
        file.write_all(&state.encode_to_vec())?;
        file.sync_all()?;
        fs::rename(&new, &self.state_path)?;
        sync_dir(&self.state_path)?;
        self.saved = (state.term, state.vote);
        Ok(())
    }
}

/// Calls `visit` with each entry the history of the journal at `path` holds, oldest first: those
/// its archive holds, then those after its snapshot. Writes nothing, so it can read a stopped
/// node's journal, or a copy. The log may end in entries that never committed.
///
/// Returns the first entry missing, if the history has a gap, as it does where the node took a
/// leader's snapshot in place of entries it lacked. Nothing after a gap is visited.
pub(crate) fn history(
    path: &Path,
    mut visit: impl FnMut(Entry) -> Result<()>,
) -> Result<Option<u64>> {
    let mut segments = Vec::new();
    match fs::read_dir(path.with_extension("archive")) {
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
        while let Some(frame) = next_frame(&mut rest) {
            let entry = Entry::decode(frame)
                .map_err(|err| Error::Corrupt(format!("journal archive: {err}")))?;
            if let Some(gap) = take(entry, &mut next, &mut visit)? {
                return Ok(Some(gap));
            }
        }
    }
    let log = parse(&read(path)?)?;
    if log
        .snapshot
        .is_some_and(|snapshot| snapshot.get_metadata().index >= next)
    {
        return Ok(Some(next));
    }
    for entry in log.entries {
        if let Some(gap) = take(entry, &mut next, &mut visit)? {
            return Ok(Some(gap));
        }
    }
    Ok(None)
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

/// A log as its file holds it, up to the first damaged frame.
struct Parsed {
    /// `None` without a whole first frame: the journal is new, or its first write didn't finish.
    snapshot: Option<Snapshot>,
    /// Those after the snapshot.
    entries: Vec<Entry>,
    /// File offset where the snapshot's frame ends and the entries start.
    start: u64,
    /// File offset where each entry ends.
    ends: Vec<u64>,
}

fn parse(bytes: &[u8]) -> Result<Parsed> {
    let mut rest = bytes;
    let snapshot = next_frame(&mut rest)
        .map(Snapshot::decode)
        .transpose()
        .map_err(|err| Error::Corrupt(format!("journal snapshot: {err}")))?;
    let start = (bytes.len() - rest.len()) as u64;
    let covered = snapshot
        .as_ref()
        .map_or(0, |snapshot| snapshot.get_metadata().index);
    let mut entries = Vec::new();
    let mut ends = Vec::new();
    while let Some(frame) = next_frame(&mut rest) {
        let entry =
            Entry::decode(frame).map_err(|err| Error::Corrupt(format!("journal: {err}")))?;
        if entry.index != covered + entries.len() as u64 + 1 {
            return Err(Error::Corrupt(format!(
                "journal: entry {} out of place",
                entry.index
            )));
        }
        entries.push(entry);
        ends.push((bytes.len() - rest.len()) as u64);
    }
    Ok(Parsed {
        snapshot,
        entries,
        start,
        ends,
    })
}

/// The file at `path`, or nothing if there is none.
fn read(path: &Path) -> Result<Vec<u8>> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err.into()),
    }
}

/// Writes `snapshot`, then `entries` already framed, to a new file that takes the place of the
/// one at `path` once it is on disk. Returns the file, open to append, and where the entries
/// start.
fn replace(path: &Path, snapshot: &Snapshot, entries: &[u8]) -> Result<(File, u64)> {
    let mut bytes = Vec::new();
    push_frame(&mut bytes, &snapshot.encode_to_vec());
    let start = bytes.len() as u64;
    bytes.extend(entries);
    let new = path.with_extension("compacting");
    let mut file = File::create(&new)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&new, path)?;
    // A renamed file survives a machine crash only once its directory entry is on disk too.
    sync_dir(path)?;
    let file = OpenOptions::new().read(true).append(true).open(path)?;
    Ok((file, start))
}

fn sync_dir(path: &Path) -> Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    File::open(dir.unwrap_or(Path::new(".")))?.sync_all()?;
    Ok(())
}

fn push_frame(out: &mut Vec<u8>, body: &[u8]) {
    let len = (body.len() as u64).to_le_bytes();
    out.extend(checksum(len, body).to_le_bytes());
    out.extend(len);
    out.extend(body);
}

/// Splits the next intact frame off `rest`. `None` means the end of the log or a damaged frame.
fn next_frame<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (crc, after_crc) = rest.split_first_chunk::<4>()?;
    let (len, after_len) = after_crc.split_first_chunk::<8>()?;
    let body = after_len.get(..usize::try_from(u64::from_le_bytes(*len)).ok()?)?;
    if checksum(*len, body) != u32::from_le_bytes(*crc) {
        return None;
    }
    *rest = &after_len[body.len()..];
    Some(body)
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

    fn entries(path: &Path) -> Vec<Entry> {
        Journal::open(path).unwrap().2
    }

    /// The indexes of the entries in the journal's history, and where it has a gap.
    fn indexes(path: &Path) -> (Vec<u64>, Option<u64>) {
        let mut indexes = Vec::new();
        let gap = history(path, |entry| {
            indexes.push(entry.index);
            Ok(())
        })
        .unwrap();
        (indexes, gap)
    }

    #[test]
    fn entries_and_state_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _, state) = Journal::open(&path).unwrap();
        assert_eq!(state, HardState::default());
        journal.append(&[entry(1, 1), entry(2, 2)]).unwrap();
        let state = HardState {
            term: 3,
            vote: 2,
            commit: 1,
        };
        journal.save_state(&state).unwrap();

        let (_, snapshot, entries, saved) = Journal::open(&path).unwrap();
        assert_eq!(snapshot, Snapshot::default());
        assert_eq!(entries, [entry(1, 1), entry(2, 2)]);
        assert_eq!(saved, state);
    }

    #[test]
    fn damaged_tail_is_dropped() {
        // A process crash leaves part of a frame; a machine crash can leave zeros.
        let mut frame = Vec::new();
        push_frame(&mut frame, &entry(2, 1).encode_to_vec());
        for tail in [&frame[..10], &[0; 16]] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal");
            let (mut journal, _, _, _) = Journal::open(&path).unwrap();
            journal.append(&[entry(1, 1)]).unwrap();
            journal.file.write_all(tail).unwrap();

            let (mut journal, _, kept, _) = Journal::open(&path).unwrap();
            assert_eq!(kept, [entry(1, 1)]);

            journal.append(&[entry(2, 1)]).unwrap();
            assert_eq!(entries(&path), [entry(1, 1), entry(2, 1)]);
        }
    }

    #[test]
    fn an_entry_is_all_or_nothing() {
        // A crash while an entry is written must not keep its first part.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _, _) = Journal::open(&path).unwrap();
        journal.append(&[entry(1, 1)]).unwrap();
        let len = journal.file.metadata().unwrap().len();
        journal.file.set_len(len - 1).unwrap();

        assert!(entries(&path).is_empty());
    }

    #[test]
    fn overwritten_entries_stay_gone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _, _) = Journal::open(&path).unwrap();
        journal
            .append(&[entry(1, 1), entry(2, 1), entry(3, 1)])
            .unwrap();
        journal.append(&[entry(2, 2)]).unwrap();

        assert_eq!(entries(&path), [entry(1, 1), entry(2, 2)]);
    }

    #[test]
    fn a_compacted_log_starts_from_its_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _, _) = Journal::open(&path).unwrap();
        let log: Vec<Entry> = (1..=5).map(|index| entry(index, 1)).collect();
        journal.append(&log).unwrap();
        journal.compact(&snapshot(3)).unwrap();
        journal.append(&[entry(5, 2), entry(6, 2)]).unwrap();

        let (mut journal, kept, entries, _) = Journal::open(&path).unwrap();
        assert_eq!(kept, snapshot(3));
        assert_eq!(entries, [entry(4, 1), entry(5, 2), entry(6, 2)]);

        // Compacting again, through the last entry, leaves only the snapshot.
        journal.compact(&snapshot(6)).unwrap();
        let (_, kept, entries, _) = Journal::open(&path).unwrap();
        assert_eq!((kept, entries), (snapshot(6), Vec::new()));
    }

    #[test]
    fn compacting_archives_what_it_trims() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _, _) = Journal::open(&path).unwrap();
        let log: Vec<Entry> = (1..=5).map(|index| entry(index, 1)).collect();
        journal.append(&log).unwrap();
        journal.compact(&snapshot(2)).unwrap();
        journal.compact(&snapshot(3)).unwrap();
        // A full segment is followed by a new one.
        journal.segment.as_mut().unwrap().1 = SEGMENT;
        journal.compact(&snapshot(4)).unwrap();
        let archive = path.with_extension("archive");
        assert_eq!(fs::read_dir(&archive).unwrap().count(), 2);
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

        // A crash leaves half a frame at the end of the segment, and the next opening starts
        // another.
        let segment = archive.join(format!("{:020}", 4));
        OpenOptions::new()
            .append(true)
            .open(&segment)
            .unwrap()
            .write_all(&[7; 10])
            .unwrap();
        let (mut journal, _, _, _) = Journal::open(&path).unwrap();
        journal.append(&[entry(6, 1)]).unwrap();
        journal.compact(&snapshot(5)).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5, 6], None));
    }

    #[test]
    fn a_history_takes_each_entry_once_and_stops_at_a_gap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _, _) = Journal::open(&path).unwrap();
        let log: Vec<Entry> = (1..=5).map(|index| entry(index, 1)).collect();
        journal.append(&log).unwrap();
        // A crash while archiving, before the log was trimmed, leaves part of the last frame.
        journal.archive(3).unwrap();
        let segment = path.with_extension("archive").join(format!("{:020}", 1));
        let file = OpenOptions::new().write(true).open(&segment).unwrap();
        file.set_len(file.metadata().unwrap().len() - 1).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

        let (mut journal, _, _, _) = Journal::open(&path).unwrap();
        journal.compact(&snapshot(4)).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

        // A leader's snapshot in place of entries 5 to 9.
        journal.restore(&snapshot(9)).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4], Some(5)));
        journal.append(&[entry(10, 2)]).unwrap();
        journal.compact(&snapshot(10)).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4], Some(5)));
    }

    #[test]
    fn a_restored_snapshot_replaces_the_whole_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _, _) = Journal::open(&path).unwrap();
        journal.append(&[entry(1, 1), entry(2, 1)]).unwrap();
        journal.restore(&snapshot(9)).unwrap();
        let (_, kept, entries, _) = Journal::open(&path).unwrap();
        assert_eq!((kept, entries), (snapshot(9), Vec::new()));
        journal.append(&[entry(10, 2)]).unwrap();

        let (_, kept, entries, _) = Journal::open(&path).unwrap();
        assert_eq!((kept, entries), (snapshot(9), vec![entry(10, 2)]));
    }

    #[test]
    fn a_log_wants_compacting_once_it_outgrows_its_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _, _) = Journal::open(&path).unwrap();
        let big = |index| Entry {
            index,
            data: vec![0; 40 << 10],
            ..Entry::default()
        };
        journal.append(&[big(1)]).unwrap();
        assert!(!journal.wants_compaction(), "small logs stay");
        journal.append(&[big(2)]).unwrap();
        assert!(journal.wants_compaction());

        let mut large = snapshot(2);
        large.data = vec![0; 100 << 10];
        journal.compact(&large).unwrap();
        journal.append(&[big(3), big(4)]).unwrap();
        assert!(
            !journal.wants_compaction(),
            "the log is smaller than its snapshot"
        );
        journal.append(&[big(5)]).unwrap();
        assert!(journal.wants_compaction());
    }
}
