//! Reads the files of a stopped node, to back it up or to replay it.
//!
//! Nothing here creates, repairs or writes a file, so what it reads can be the only copy.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use raft::eraftpb::Entry;

use super::archive::Trimmed;
use super::groups::{Group, parse, short};
use super::{Locked, archive};
use crate::{Error, Result};

/// A stopped node held exclusively for copying. Inspection never creates or repairs a file.
#[derive(Debug)]
pub struct Inspection {
    lock: Locked,
    pub id: u128,
    pub partitions: u64,
    groups: BTreeMap<u64, Group>,
    /// The last entry covered by each snapshot that a group's store holds.
    stored: BTreeMap<u64, u64>,
}

impl Inspection {
    pub fn open<E: From<Error> + From<io::Error>>(
        path: &Path,
        max_depth: u8,
        check: impl Fn(&[u8]) -> Result<(), E>,
    ) -> Result<Self, E> {
        let lock = Locked::at(File::open(path)?, path)?;
        let bytes = fs::read(path)?;
        let parsed = parse(&bytes)?;
        if parsed.torn {
            return Err(
                Error::Corrupt("journal: incomplete tail, reopen before backup".into()).into(),
            );
        }
        let layout = parsed.layout;
        if layout[1..10] != [0; 9] || layout[0] > max_depth {
            return Err(Error::Unsupported("non-node backups").into());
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
            return Err(Error::Corrupt("journal: invalid node".into()).into());
        }
        let partitions = 1 << layout[0];
        let mut groups = BTreeMap::new();
        let mut stored = BTreeMap::new();
        for (group, (saved, spans)) in parsed.groups {
            if group >= partitions {
                return Err(Error::WrongPartition.into());
            }
            if saved.stored {
                stored.insert(group, saved.snapshot.get_metadata().index);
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
            stored,
        })
    }

    pub fn store_range(&self, group: u64) -> (u64, u64) {
        self.groups.get(&group).map_or((0, 0), Group::store_range)
    }

    /// The last entry covered by the snapshot the group's log starts from, if its store holds it.
    pub fn stored(&self, group: u64) -> Option<u64> {
        self.stored.get(&group).copied()
    }

    /// Returns the first entry that the group's history holds. A bound costs an archive its front but
    /// never its newest segment, so a compacted log with no segments is still missing entry 1.
    pub fn check_archive<E: From<Error> + From<io::Error>>(
        &self,
        group: u64,
        segments: &BTreeMap<u64, PathBuf>,
        check: impl Fn(&[u8]) -> Result<(), E>,
    ) -> Result<u64, E> {
        let empty = Group::default();
        let spans = self.groups.get(&group).unwrap_or(&empty);
        let first = segments.keys().next().copied().unwrap_or(1);
        let trimmed = Trimmed {
            id: group,
            group: spans,
            wal: &self.lock,
            segments,
        };
        let gap = trimmed.visit(first, |entry| check(&entry.data))?;
        if let Some(index) = gap {
            return Err(
                Error::Corrupt(format!("archive: group {group} missing index {index}")).into(),
            );
        }
        Ok(first)
    }
}

/// The last known commit can lag the tail when a replica has not persisted a commit-only update.
#[derive(Debug)]
pub struct History {
    pub gap: Option<u64>,
    pub committed: u64,
    pub last: u64,
}

/// Calls `visit` with each entry the history of group `id` in the journal at `path` holds, oldest
/// first: those its archive holds, then those after its snapshot. Writes nothing, so it can read
/// a stopped node's journal, or a copy. The log may end in entries that never committed.
///
/// Returns the first entry missing, if the history has a gap, as it does where the node took a
/// leader's snapshot in place of entries it lacked, or at entry 1 where it deleted its oldest
/// history. Nothing after a gap is visited.
pub fn history<E: From<Error> + From<io::Error>>(
    path: &Path,
    depth: u8,
    id: u64,
    mut visit: impl FnMut(Entry) -> Result<(), E>,
) -> Result<History, E> {
    let mut wal = File::open(path)?;
    let mut bytes = Vec::new();
    wal.read_to_end(&mut bytes)?;
    let mut journal = parse(&bytes)?;
    if journal.torn {
        return Err(Error::Corrupt("journal: incomplete tail, reopen before replay".into()).into());
    }
    if journal.layout[0] != depth
        || (depth < 64 && id >= 1 << depth)
        || (journal.layout[1] == 1 && journal.layout[2..10] != id.to_le_bytes())
    {
        return Err(Error::WrongPartition.into());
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
    let trimmed = Trimmed {
        id,
        group: &group,
        wal: &wal,
        segments: &segments,
    };
    if let Some(gap) = trimmed.visit(1, &mut visit)? {
        return Ok(report(Some(gap)));
    }
    // parse() checked the live suffix is contiguous from covered + 1.
    for entry in saved.entries {
        visit(entry)?;
    }
    Ok(report(None))
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;

    use prost::Message as _;
    use raft::eraftpb::HardState;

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
        let report = history(&path, 3, 0, |_| Ok::<_, Error>(())).unwrap();
        assert_eq!((report.committed, report.last, report.gap), (1, 2, None));
    }

    #[test]
    fn replay_checks_the_overlap_before_visiting_a_repeated_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        let trim = compact(&mut journal.archive(0), 1..=3, 1);
        journal.write(0, vec![entries(1..=3, 1), trim]).unwrap();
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
            history(&path, 3, 0, |_| Ok::<_, Error>(())),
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
        let mut archive = journal.archive(0);
        journal
            .write(0, vec![compact(&mut archive, 1..=2, 1)])
            .unwrap();
        // Entries 3 and 4 reached the segment before their compaction reached the WAL.
        archive.append(&[entry(3, 1), entry(4, 1)]).unwrap();
        drop(journal);
        let segment = path
            .with_extension("archive")
            .join("0")
            .join(format!("{:020}", 1));
        let files = BTreeMap::from([(1, segment.clone())]);
        let check = || {
            Inspection::open(&path, 3, |_| Ok::<_, Error>(()))?
                .check_archive(0, &files, |_| Ok::<_, Error>(()))
        };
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
            history(&path, 3, 0, |_| Ok::<_, Error>(())),
            Err(Error::Corrupt(_))
        ));
        let mut conflict = Vec::new();
        for i in 1..=3 {
            let term = if i == 3 { 2 } else { 1 };
            push_frame(&mut conflict, &entry(i, term).encode_to_vec());
        }
        fs::write(&segment, conflict).unwrap();
        assert!(matches!(
            history(&path, 3, 0, |_| Ok::<_, Error>(())),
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
        journal.archive(0).append(&trimmed).unwrap();
        let segment = path
            .with_extension("archive")
            .join("0")
            .join(format!("{:020}", 1));
        let file = OpenOptions::new().write(true).open(&segment).unwrap();
        file.set_len(file.metadata().unwrap().len() - 1).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

        drop(journal);
        let mut journal = open(&path);
        let mut archive = journal.archive(0);
        journal
            .write(0, vec![compact(&mut archive, 1..=4, 1)])
            .unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

        // A leader's snapshot in place of entries 5 to 9.
        journal.write(0, vec![Write::Restore(snapshot(9))]).unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4], Some(5)));
        journal.write(0, vec![entries(10..=10, 2)]).unwrap();
        journal
            .write(0, vec![compact(&mut archive, 10..=10, 2)])
            .unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3, 4], Some(5)));
    }

    #[test]
    fn a_snapshot_after_an_interrupted_archive_is_a_gap_and_not_damage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = open(&path);
        let mut archive = journal.archive(0);
        journal.write(0, vec![entries(1..=6, 1)]).unwrap();
        journal
            .write(0, vec![compact(&mut archive, 1..=2, 1)])
            .unwrap();
        // The node stops after archiving 3 to 5, before the log records it.
        archive
            .append(&[entry(3, 1), entry(4, 1), entry(5, 1)])
            .unwrap();
        drop(journal);

        let mut journal = open(&path);
        let mut archive = journal.archive(0);
        journal
            .write(0, vec![compact(&mut archive, 3..=3, 1)])
            .unwrap();
        journal.write(0, vec![Write::Restore(snapshot(9))]).unwrap();
        journal.write(0, vec![entries(10..=10, 2)]).unwrap();
        journal
            .write(0, vec![compact(&mut archive, 10..=10, 2)])
            .unwrap();
        assert_eq!(indexes(&path), (vec![1, 2, 3], Some(4)));
    }
}
