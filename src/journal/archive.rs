//! The entries that compaction trims from a group's log, kept for replay and backup.
//!
//! A group's archive is a directory of segments: files of frames, each named by the index of its
//! first entry. A segment is synced before the log records the compaction. Each opening starts a new
//! segment, as does a segment that has grown past 64 MiB, so the only damage a segment can have is a
//! tail its last append didn't finish, whose entries the log still holds.
//!
//! Replay and backup read the same prefix. A gap ends replay at the last known entry and prevents
//! publication of a backup.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use prost::Message as _;
use raft::eraftpb::Entry;

use super::frame::{encode_frame, next_frame, push_frame};
use super::groups::{Group, decode, read_span};
use super::{HEADER, sync_dir};
use crate::{Error, Result};

/// A segment that has grown past this is followed by a new one, so that a reader holds one segment
/// at a time. etcd cuts its log into files of 64 MB.
const SEGMENT: u64 = 64 << 20;

/// One group's archive, for appending.
pub(crate) struct Archive {
    dir: PathBuf,
    /// The segment entries go to, and its length, once an append since opening has started one.
    segment: Option<(File, u64)>,
}

impl Archive {
    pub(super) fn new(dir: PathBuf) -> Self {
        Self { dir, segment: None }
    }

    /// Makes `trimmed`, the group's next entries, durable.
    pub(crate) fn append(&mut self, trimmed: &[Entry]) -> Result<()> {
        let Some(first) = trimmed.first().map(|entry| entry.index) else {
            return Ok(());
        };
        let mut frames = Vec::new();
        for entry in trimmed {
            encode_frame(&mut frames, entry.encoded_len(), |out| {
                entry.encode(out).expect("a Vec grows to fit");
            });
        }
        let (segment, len) = match &mut self.segment {
            Some(segment) if segment.1 < SEGMENT => segment,
            segment => {
                let node = self.dir.parent().expect("the archives' directory");
                fs::create_dir_all(&self.dir)?;
                sync_dir(&self.dir)?;
                sync_dir(node)?;
                // A segment of the same name holds only an append the log was never trimmed behind,
                // or the log would start after it.
                let path = self.dir.join(format!("{first:020}"));
                let file = File::create(&path)?;
                sync_dir(&path)?;
                segment.insert((file, 0))
            }
        };
        segment.write_all(&frames)?;
        segment.sync_data()?;
        *len += frames.len() as u64;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn fill_segment(&mut self) {
        self.segment.as_mut().expect("a segment is open").1 = SEGMENT;
    }
}

pub(crate) fn directory(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(Error::Corrupt("expected archive directory".into())),
    }
}

pub(crate) fn segments(dir: &Path) -> Result<BTreeMap<u64, PathBuf>> {
    let mut segments = BTreeMap::new();
    if directory(dir)? {
        for file in fs::read_dir(dir)? {
            let file = file?;
            let name = file.file_name();
            let first = name.to_str().and_then(|s| s.parse::<u64>().ok());
            let Some(first) = first.filter(|&n| n != 0 && name == format!("{n:020}").as_str())
            else {
                return Err(Error::Corrupt("archive: invalid segment name".into()));
            };
            if !file.file_type()?.is_file() {
                return Err(Error::Corrupt("archive: expected a regular segment".into()));
            }
            segments.insert(first, file.path());
        }
    }
    Ok(segments)
}

/// How much of a segment precedes a gap, which a leader's snapshot leaves in the entries.
fn before_gap(bytes: &[u8], start: u64) -> Result<usize> {
    let mut rest = bytes;
    for index in start.. {
        let len = bytes.len() - rest.len();
        match next_frame(&mut rest)? {
            Some(body) if decode::<Entry>(body)?.index <= index => {}
            Some(_) => return Ok(len),
            None => break,
        }
    }
    Ok(bytes.len())
}

impl Group {
    /// A crash can leave a whole or partial append ahead of the durable compaction.
    /// A later segment starts again at the first index the WAL still owned after
    /// that crash. Every surplus byte must match the next segment or the live WAL.
    pub(super) fn visit_archive(
        &self,
        group: u64,
        wal: &File,
        segments: &BTreeMap<u64, PathBuf>,
        mut visit: impl FnMut(Entry) -> Result<()>,
    ) -> Result<Option<u64>> {
        let covered = self.covered;
        let last = covered + self.entries.len() as u64;
        let mut segments = segments.iter().peekable();
        let mut next = 1;
        let mut surplus = Vec::new();
        let invalid =
            || Error::Corrupt(format!("archive: incomplete or conflicting group {group}"));
        while let Some((&start, path)) = segments.next() {
            let end = segments.peek().map_or(covered + 1, |&(&index, _)| index);
            if start > next && next <= covered {
                return Ok(Some(next));
            }
            if start != next || start > last || end > covered + 1 {
                return Err(invalid());
            }
            let bytes = fs::read(path)?;
            let common = before_gap(&bytes, start)?.min(surplus.len());
            if bytes[..common] != surplus[..common] {
                return Err(invalid());
            }
            let mut rest = bytes.as_slice();
            while next < end {
                let Some(body) = next_frame(&mut rest)? else {
                    return Ok(Some(next));
                };
                let entry: Entry = decode(body)?;
                if entry.index > next {
                    return Ok(Some(next));
                }
                if entry.index < next {
                    return Err(invalid());
                }
                visit(entry)?;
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
            return Ok(Some(next));
        }
        let mut rest = surplus.as_slice();
        for &span in &self.entries {
            if rest.is_empty() {
                break;
            }
            let frame = read_span(wal, span)?;
            let body = next_frame(&mut frame.as_slice())?.ok_or_else(invalid)?;
            let mut expected = Vec::new();
            push_frame(&mut expected, body.get(HEADER..).ok_or_else(invalid)?);
            let common = expected.len().min(rest.len());
            if rest[..common] != expected[..common] {
                return Err(invalid());
            }
            rest = &rest[common..];
        }
        if !rest.is_empty() {
            return Err(invalid());
        }
        Ok(None)
    }
}
