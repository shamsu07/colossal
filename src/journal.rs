//! A node's Raft log and hard state on disk.
//!
//! The log is an append-only file of frames: a CRC-32, a length, and a protobuf `Entry`. Appends
//! are synced before they return, so a crash can only damage the unacknowledged tail, and opening
//! drops everything from the first bad frame. The hard state is a separate file, replaced whole.
//!
//! After a failed write, memory may not match the files: reopen before using the journal again.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use prost::Message as _;
use raft::eraftpb::{Entry, HardState};

use crate::{Error, Result};

pub(crate) struct Journal {
    file: File,
    state_path: PathBuf,
    /// File offset where each entry ends: entry `i` ends at `ends[i - 1]`.
    ends: Vec<u64>,
    /// The term and vote on disk.
    saved: (u64, u64),
}

impl Journal {
    /// Opens or creates the journal at `path`, returning the entries and hard state it holds.
    pub(crate) fn open(path: &Path) -> Result<(Self, Vec<Entry>, HardState)> {
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(path)?;
        // A new file survives a machine crash only once its directory entry is on disk too.
        sync_dir(path)?;

        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let mut entries = Vec::new();
        let mut ends = Vec::new();
        let mut rest = bytes.as_slice();
        while let Some(frame) = next_frame(&mut rest) {
            let entry =
                Entry::decode(frame).map_err(|err| Error::Corrupt(format!("journal: {err}")))?;
            if entry.index != entries.len() as u64 + 1 {
                return Err(Error::Corrupt(format!(
                    "journal: entry {} out of place",
                    entry.index
                )));
            }
            entries.push(entry);
            ends.push((bytes.len() - rest.len()) as u64);
        }
        file.set_len(ends.last().copied().unwrap_or(0))?;

        let state_path = path.with_extension("state");
        let state = match fs::read(&state_path) {
            Ok(bytes) => HardState::decode(bytes.as_slice())
                .map_err(|err| Error::Corrupt(format!("hard state: {err}")))?,
            Err(err) if err.kind() == ErrorKind::NotFound => HardState::default(),
            Err(err) => return Err(err.into()),
        };
        let journal = Self {
            file,
            state_path,
            ends,
            saved: (state.term, state.vote),
        };
        Ok((journal, entries, state))
    }

    /// Durably appends `entries`, replacing any from the first one's index on.
    pub(crate) fn append(&mut self, entries: &[Entry]) -> Result<()> {
        let Some(first) = entries.first() else {
            return Ok(());
        };
        let kept = usize::try_from(first.index - 1).unwrap_or(usize::MAX);
        assert!(
            kept <= self.ends.len(),
            "raft-rs appended entry {} after a gap",
            first.index
        );
        self.ends.truncate(kept);
        let start = self.ends.last().copied().unwrap_or(0);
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
    use super::*;

    fn entry(index: u64, term: u64) -> Entry {
        Entry {
            index,
            term,
            data: format!("entry {index} of term {term}").into_bytes(),
            ..Entry::default()
        }
    }

    fn entries(path: &Path) -> Vec<Entry> {
        Journal::open(path).unwrap().1
    }

    #[test]
    fn entries_and_state_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, state) = Journal::open(&path).unwrap();
        assert_eq!(state, HardState::default());
        journal.append(&[entry(1, 1), entry(2, 2)]).unwrap();
        let state = HardState {
            term: 3,
            vote: 2,
            commit: 1,
        };
        journal.save_state(&state).unwrap();

        let (_, entries, saved) = Journal::open(&path).unwrap();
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
            let (mut journal, _, _) = Journal::open(&path).unwrap();
            journal.append(&[entry(1, 1)]).unwrap();
            journal.file.write_all(tail).unwrap();

            let (mut journal, kept, _) = Journal::open(&path).unwrap();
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
        let (mut journal, _, _) = Journal::open(&path).unwrap();
        journal.append(&[entry(1, 1)]).unwrap();
        let len = journal.file.metadata().unwrap().len();
        journal.file.set_len(len - 1).unwrap();

        assert!(entries(&path).is_empty());
    }

    #[test]
    fn overwritten_entries_stay_gone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _) = Journal::open(&path).unwrap();
        journal
            .append(&[entry(1, 1), entry(2, 1), entry(3, 1)])
            .unwrap();
        journal.append(&[entry(2, 2)]).unwrap();

        assert_eq!(entries(&path), [entry(1, 1), entry(2, 2)]);
    }
}
