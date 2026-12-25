//! What a journal's file holds of each group: where its live frames are, and its log as they give
//! it back.
//!
//! Writing a frame and reading it back must move its group alike, so both go through
//! [`Group::entry`], [`Group::compact`] and [`Group::restore`].

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

use prost::Message;
use raft::eraftpb::{Entry, Snapshot};

use super::frame::{after_gap, is_torn, next_frame, next_start};
use super::{BASE, COMPACT, ENTRY, FORMAT, FORMAT_WITHOUT_GAPS, MARK, RESTORE, STATE, Saved};
use crate::{Error, Result};

/// Where one group's live frames are.
#[derive(Debug, Default)]
pub(super) struct Group {
    /// The last entry the snapshot covers.
    pub(super) covered: u64,
    /// Index through which only this group's store holds the agent state, zero after a restore.
    pub(super) minimum: u64,
    pub(super) snapshot: Option<Span>,
    /// Entry `covered + 1 + i` is at `entries[i]`.
    pub(super) entries: Vec<Span>,
    pub(super) state: Option<Span>,
}

/// Where a frame is in the file.
#[derive(Debug, Clone, Copy)]
pub(super) struct Span {
    pub(super) at: u64,
    pub(super) len: u64,
}

impl Group {
    /// The entries the group's store may be at, first and last. It must cover the last local
    /// compaction and may contain only entries the file holds. A restored snapshot includes the
    /// agents' state, so it needs nothing of the store.
    pub(super) fn store_range(&self) -> (u64, u64) {
        (self.minimum, self.covered + self.entries.len() as u64)
    }

    /// Places entry `index`, which replaces any from there on. Fails if the log has no place for
    /// it.
    pub(super) fn entry(&mut self, index: u64, span: Span) -> Result<()> {
        let kept = index.checked_sub(self.covered + 1);
        let kept = kept.and_then(|kept| usize::try_from(kept).ok());
        let kept = kept
            .filter(|&kept| kept <= self.entries.len())
            .ok_or_else(|| Error::Corrupt(format!("journal: entry {index} out of place")))?;
        self.entries.truncate(kept);
        self.entries.push(span);
        Ok(())
    }

    /// Starts the log from a snapshot through entry `index`, and returns how many entries it covers.
    /// Fails if the log doesn't hold them.
    pub(super) fn compact(&mut self, index: u64, span: Span) -> Result<usize> {
        let covered = index.checked_sub(self.covered);
        let covered = covered.and_then(|covered| usize::try_from(covered).ok());
        let covered = covered
            .filter(|&covered| covered <= self.entries.len())
            .ok_or_else(|| Error::Corrupt(format!("journal: snapshot {index} out of place")))?;
        self.covered = index;
        self.minimum = index;
        self.snapshot = Some(span);
        self.entries.drain(..covered);
        Ok(covered)
    }

    /// Starts the log from a snapshot through entry `index`, in place of every entry.
    pub(super) fn restore(&mut self, index: u64, span: Span) {
        self.covered = index;
        self.minimum = 0;
        self.snapshot = Some(span);
        self.entries.clear();
    }

    pub(super) fn spans(&self) -> impl Iterator<Item = &Span> {
        self.snapshot.iter().chain(&self.entries).chain(&self.state)
    }
}

pub(super) fn read_span(file: &File, span: Span) -> Result<Vec<u8>> {
    let mut frame = vec![0; usize::try_from(span.len).map_err(io::Error::other)?];
    file.read_exact_at(&mut frame, span.at)?;
    Ok(frame)
}

/// A journal as its file holds it, excluding any unfinished final write.
pub(super) struct Parsed<'a> {
    pub(super) id: u128,
    pub(super) layout: &'a [u8],
    pub(super) header: &'a [u8],
    /// Where its last frame ends.
    pub(super) len: u64,
    /// Whether an unfinished write follows, and not just zeros.
    pub(super) torn: bool,
    /// Whether it has a mark, as all but older files do.
    pub(super) marked: bool,
    pub(super) groups: BTreeMap<u64, (Saved, Group)>,
}

pub(super) fn parse(bytes: &[u8]) -> Result<Parsed<'_>> {
    let mut groups: BTreeMap<u64, (Saved, Group)> = BTreeMap::new();
    let mut rest = bytes;
    let metadata = next_frame(&mut rest)?.ok_or_else(short)?;
    let header = &bytes[..bytes.len() - rest.len()];
    let has_gaps = metadata.starts_with(FORMAT);
    let (id, layout) = split_metadata(metadata)?;
    let mut marked = false;
    loop {
        let start = bytes.len() - rest.len();
        let at = start as u64;
        let Ok(Some(body)) = next_frame(&mut rest) else {
            if let Some(batch) = after_gap(bytes, start, id) {
                rest = batch;
                continue;
            }
            let next = if has_gaps {
                next_start(bytes, start)
            } else {
                start
            };
            let torn = is_torn(bytes, next, id, marked)?;
            check_commits(&groups)?;
            return Ok(Parsed {
                id,
                layout,
                header,
                len: at,
                torn,
                marked,
                groups,
            });
        };
        let span = Span {
            at,
            len: (bytes.len() - rest.len()) as u64 - at,
        };
        let (&kind, body) = body.split_first().ok_or_else(short)?;
        if kind == MARK {
            marked = true;
            continue;
        }
        let (id, body) = body.split_first_chunk().ok_or_else(short)?;
        let (saved, group) = groups.entry(u64::from_le_bytes(*id)).or_default();
        read_back(saved, group, span, kind, body)?;
    }
}

/// The journal's id, and the layout that its header binds it to.
fn split_metadata(metadata: &[u8]) -> Result<(u128, &[u8])> {
    let metadata = metadata
        .strip_prefix(FORMAT)
        .or_else(|| metadata.strip_prefix(FORMAT_WITHOUT_GAPS))
        .ok_or(Error::Unsupported("older journal formats"))?;
    let (id, layout) = metadata.split_first_chunk().ok_or_else(short)?;
    if layout.len() < 26 || !(layout.len() - 18).is_multiple_of(8) || layout[1] > 1 {
        return Err(short());
    }
    Ok((u128::from_le_bytes(*id), layout))
}

/// Does to a group what writing the frame at `span` did.
fn read_back(
    saved: &mut Saved,
    group: &mut Group,
    span: Span,
    kind: u8,
    body: &[u8],
) -> Result<()> {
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
                let covered = group.compact(index, span)?;
                saved.entries.drain(..covered);
            } else {
                group.restore(index, span);
                if kind == BASE {
                    group.minimum = index;
                }
                saved.entries.clear();
            }
            // Older files hold the data of a compaction's snapshot too.
            saved.stored = kind != RESTORE && snapshot.data.is_empty();
            saved.snapshot = snapshot;
        }
        _ => return Err(Error::Corrupt(format!("journal: frame of kind {kind}"))),
    }
    Ok(())
}

fn check_commits(groups: &BTreeMap<u64, (Saved, Group)>) -> Result<()> {
    for (saved, group) in groups.values() {
        if saved.state.commit > group.covered + group.entries.len() as u64 {
            return Err(Error::Corrupt(
                "journal: commit beyond the last entry".into(),
            ));
        }
    }
    Ok(())
}

pub(super) fn short() -> Error {
    Error::Corrupt("journal: a frame too short for its header".into())
}

pub(super) fn decode<M: Message + Default>(body: &[u8]) -> Result<M> {
    M::decode(body).map_err(|err| Error::Corrupt(format!("journal: {err}")))
}
