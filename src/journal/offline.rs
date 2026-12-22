//! Reads the files of a stopped node: to back it up, to replay it, and to import the histories of
//! nodes older than the shared journal.
//!
//! Nothing here creates, repairs or writes a file, so what it reads can be the only copy.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use raft::eraftpb::{ConfState, Entry, EntryType, HardState, Snapshot};

use super::frame::checksum;
use super::groups::{Group, decode, parse, short};
use super::{Locked, archive};
use crate::{Error, Result};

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

    pub(crate) fn check_archive(
        &self,
        group: u64,
        segments: &BTreeMap<u64, PathBuf>,
        check: impl Fn(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let empty = Group::default();
        let spans = self.groups.get(&group).unwrap_or(&empty);
        let gap = spans.visit_archive(group, &self.lock, segments, |entry| check(&entry.data))?;
        if let Some(index) = gap {
            return Err(Error::Corrupt(format!(
                "archive: group {group} missing index {index}"
            )));
        }
        Ok(())
    }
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
    let mut wal = File::open(path)?;
    let mut bytes = Vec::new();
    wal.read_to_end(&mut bytes)?;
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
    let (saved, group) = journal.groups.remove(&id).unwrap_or_default();
    drop(journal);
    drop(bytes);
    let covered = saved.snapshot.get_metadata().index;
    let last = saved.entries.last().map_or(covered, |entry| entry.index);
    let committed = covered.max(saved.state.commit);
    let report = |gap| History {
        gap,
        committed,
        last,
    };
    let archive = path.with_extension("archive");
    archive::directory(&archive)?;
    let segments = archive::segments(&archive.join(id.to_string()))?;
    if let Some(gap) = group.visit_archive(id, &wal, &segments, &mut visit)? {
        return Ok(report(Some(gap)));
    }
    // parse() checked the live suffix is contiguous from covered + 1.
    for entry in saved.entries {
        visit(entry)?;
    }
    Ok(report(None))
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

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;

    use prost::Message as _;

    use super::super::Write;
    use super::super::frame::push_frame;
    use super::super::tests::{compact, entries, entry, indexes, open, snapshot};
    use super::*;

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
    fn replay_checks_the_overlap_before_visiting_a_repeated_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal
            .write(0, vec![entries(1..=3, 1), compact(1..=3, 1)])
            .unwrap();
        drop(journal);

        let archive = path.with_extension("archive").join("0");
        let second = archive.join(format!("{:020}", 2));
        let mut suffix = Vec::new();
        for i in 2..=3 {
            push_frame(&mut suffix, &entry(i, 1).encode_to_vec());
        }
        fs::write(&second, &suffix).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3], None));

        // The older append has a valid checksum but disagrees with the restart.
        let first = archive.join(format!("{:020}", 1));
        let mut conflict = Vec::new();
        push_frame(&mut conflict, &entry(1, 1).encode_to_vec());
        let mut bad_header = conflict.clone();
        push_frame(&mut conflict, &entry(2, 2).encode_to_vec());
        bad_header.extend([7; 10]);
        fs::write(&first, bad_header).unwrap();
        assert!(matches!(
            history(&path, 3, 0, |_| Ok(())),
            Err(Error::Corrupt(_))
        ));
        fs::write(&first, &conflict).unwrap();
        let mut visited = Vec::new();
        let result = history(&path, 3, 0, |entry| {
            visited.push(entry.index);
            Ok(())
        });
        assert!(matches!(result, Err(Error::Corrupt(_))));
        assert_eq!(visited, [1]);
    }

    #[test]
    fn interrupted_archive_appends_must_match_the_remaining_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        journal.write(0, vec![entries(1..=5, 1)]).unwrap();
        journal.write(0, vec![compact(1..=2, 1)]).unwrap();
        // Entries 3 and 4 reached the segment before their compaction reached the WAL.
        journal.archive(0, &[entry(3, 1), entry(4, 1)]).unwrap();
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
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&segment, &bytes).unwrap();
        assert!(check().is_err(), "stray bytes disagree with the live log");
        assert!(matches!(
            history(&path, 3, 0, |_| Ok(())),
            Err(Error::Corrupt(_))
        ));
        let mut conflict = Vec::new();
        for i in 1..=3 {
            let term = if i == 3 { 2 } else { 1 };
            push_frame(&mut conflict, &entry(i, term).encode_to_vec());
        }
        fs::write(&segment, conflict).unwrap();
        assert!(matches!(
            history(&path, 3, 0, |_| Ok(())),
            Err(Error::Corrupt(_))
        ));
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
        let trimmed: Vec<_> = (1..=3).map(|index| entry(index, 1)).collect();
        journal.archive(0, &trimmed).unwrap();
        let segment = path
            .with_extension("archive")
            .join("0")
            .join(format!("{:020}", 1));
        let file = OpenOptions::new().write(true).open(&segment).unwrap();
        file.set_len(file.metadata().unwrap().len() - 1).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

        drop(journal);
        let mut journal = open(&path);
        journal.write(0, vec![compact(1..=4, 1)]).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

        // A leader's snapshot in place of entries 5 to 9.
        journal.write(0, vec![Write::Restore(snapshot(9))]).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4], Some(5)));
        journal.write(0, vec![entries(10..=10, 2)]).unwrap();
        journal.write(0, vec![compact(10..=10, 2)]).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4], Some(5)));
    }
}
