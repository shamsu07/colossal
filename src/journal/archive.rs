//! Read the same archive prefix for replay and backup. A gap ends replay
//! at the last known entry and prevents publication of a backup.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use raft::eraftpb::Entry;

use super::HEADER;
use super::frame::{next_frame, push_frame};
use super::groups::{Group, decode, read_span};
use crate::{Error, Result};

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
            let common = bytes.len().min(surplus.len());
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
