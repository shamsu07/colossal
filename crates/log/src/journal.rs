//! A node's Raft logs on disk: one file for the logs of all its groups, and an archive of the
//! entries compaction trims.
//!
//! The groups share the file so that one sync makes what all of them wrote durable, as TiKV's
//! raft-engine shares one log among a store's regions. A versioned header binds the file
//! to its stores and topology. Each frame holds a checked length and a checksummed body that
//! names its kind and group and holds a protobuf. An `Entry`
//! replaces the group's entries from its index on, a `HardState` replaces the group's, and a
//! `Snapshot` starts the group's log, after the entries it covers or in place of all of them.
//!
//! The file ends in zeros that appends overwrite, as in `PostgreSQL`'s log. A sync that also
//! has to record new blocks and a new length waits for the file system's own log. On a cloud disk
//! that took 2.9 ms instead of 0.9 ms.
//!
//! Opening discards only what a power cut can leave: a last write that isn't all there. Its missing
//! sectors are still zero, as etcd tells a torn record. Each batch starts with a mark that says how
//! much before it was durable, and a rewritten file ends with one, so only damage after that is
//! taken for a torn write. Any other damage requires repair.
//!
//! Threads can write several batches at once (see [`Append`]). A power cut may then keep a later one
//! and lose an earlier one. Opening stops at the first that isn't all there, so nothing may rely on
//! a batch until every batch before it is durable.
//!
//! Frames that later ones replace stay in the file until it is rewritten. Once the file is more
//! than twice what is live, and at least 64 MiB, a sync writes the live frames to a new file and
//! renames it over the old one, so a crash leaves one or the other whole. Redis rewrites its
//! append-only file on the same rule. A server prepares that file ahead, zeros and all, as etcd
//! does its next segment, and moves to it early rather than hold up a sync to write more zeros.
//!
//! Before a compaction is written, its caller must have put the snapshot in the group's store, since
//! megabytes of it here would hold up every group's commits. The entries it trims must be in the
//! group's [`Archive`], which keeps its history on disk for replay.
//!
//! After a failed write, memory may not match the file, so the journal refuses everything until it
//! is opened again.

mod append;
pub mod archive;
mod frame;
mod groups;
mod next;
mod offline;
mod open;
#[cfg(test)]
mod tests;
mod zeros;

pub use append::Append;
pub use archive::Archive;
use frame::{PAGE, encode_frame, mark};
use groups::{Group, Span};
pub use next::Next;
pub use offline::{History, Inspection, history};
use open::Locked;
use zeros::add_zeros;

use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use prost::Message;
use raft::eraftpb::{Entry, HardState, Snapshot, SnapshotMetadata};

use crate::{Error, Result};

/// A file smaller than this isn't worth the syncs of rewriting while it has zeros left. A [`Next`]
/// is this long.
const MIN_REWRITE: u64 = 64 << 20;

/// How many zeros go after the last frame when the file has run out of them. More would hold up the
/// sync that writes them for longer, and fewer would hold up more syncs.
const RESERVE: usize = 4 << 20;

/// What a frame holds.
const ENTRY: u8 = 0;
const STATE: u8 = 1;
const COMPACT: u8 = 2;
const RESTORE: u8 = 3;
/// A snapshot that replaces the log and requires a local store checkpoint.
/// Used by rewrites and by peer transfers with a separately synced store.
const BASE: u8 = 4;
/// Starts a batch. Holds the journal's id, which agents can't know, so nothing they write passes
/// for one.
const MARK: u8 = 5;

const FORMAT: &[u8; 8] = b"COLWAL\0\x03";
/// No gaps between batches. Opening rewrites such a file, since a build that expects none would
/// drop what follows one.
const FORMAT_WITHOUT_GAPS: &[u8; 8] = b"COLWAL\0\x02";

/// The kind and the group, before a frame's protobuf.
const HEADER: usize = 9;

#[derive(Debug)]
pub struct Journal {
    path: PathBuf,
    file: Locked,
    id: u128,
    header: Vec<u8>,
    /// Where the next frame goes.
    len: u64,
    /// The file's length, which is zeros from `len` on.
    reserved: u64,
    /// How much of the file is durable.
    synced: u64,
    groups: BTreeMap<u64, Group>,
    /// The length at which the file may be mostly dead: twice what was live when last counted.
    rewrite_at: u64,
    next: Option<Next>,
    /// Whether the caller has the next file, to prepare it.
    preparing: bool,
    /// Set while a change may write, and left set if it fails.
    stopped: bool,
    pub sample: Option<JournalSample>,
}

/// Successful journal operations since the last TCP server sample.
#[derive(Debug, Default)]
pub struct JournalSample {
    pub bytes: u64,
    pub appends: u64,
    pub append: Duration,
    pub compactions: u64,
    pub syncs: u64,
    pub sync: Duration,
    pub longest: Duration,
    pub rewrites: u64,
}

impl JournalSample {
    fn record_sync(&mut self, took: Duration) {
        self.syncs += 1;
        self.sync += took;
        self.longest = self.longest.max(took);
    }
}

/// What the journal holds of one group: the snapshot its log starts from, the entries after it,
/// and its hard state.
#[derive(Debug, Default)]
pub struct Saved {
    pub snapshot: Snapshot,
    /// Whether the snapshot's data is in the group's store and not here.
    pub stored: bool,
    pub entries: Vec<Entry>,
    pub state: HardState,
}

/// A change to a group's log, for [`Journal::write`].
#[derive(Debug)]
pub enum Write {
    /// Replaces the entries from the first one's index on.
    Entries(Vec<Entry>),
    State(HardState),
    /// Starts the log from a snapshot of what the entries it covers built, which the group's store
    /// already has. The entries are all that the log holds through the snapshot, and the group's
    /// [`Archive`] already has them.
    Compact(SnapshotMetadata),
    /// Starts the log from a snapshot that a leader sent in place of entries this log lacks or
    /// holds differently.
    Restore(Snapshot),
    /// As Restore, with the snapshot in a durable store instead of the frame.
    Install(SnapshotMetadata),
}

/// A snapshot whose data is in the group's store.
fn stored(metadata: SnapshotMetadata) -> Snapshot {
    Snapshot {
        data: Vec::new(),
        metadata: Some(metadata),
    }
}

impl Journal {
    pub fn store_range(&self, id: u64) -> (u64, u64) {
        self.groups.get(&id).map_or((0, 0), Group::store_range)
    }

    pub fn id(&self) -> u128 {
        self.id
    }

    /// Where group `id`'s trimmed entries go.
    pub fn archive(&self, id: u64) -> Archive {
        Archive::new(self.path.with_extension("archive").join(id.to_string()))
    }

    /// Appends `writes` to the log of group `id`, in order. They are durable once synced.
    pub fn write(&mut self, id: u64, writes: Vec<Write>) -> Result<()> {
        self.write_batch([(id, writes)])
    }

    pub fn write_batch(
        &mut self,
        groups: impl IntoIterator<Item = (u64, Vec<Write>)>,
    ) -> Result<()> {
        self.change(|journal| {
            let append = journal.stage(groups);
            Ok(journal.file.write_all_at(&append.bytes, append.at)?)
        })
    }

    /// Whether the next batch can be staged for another thread. Otherwise the file has to grow or
    /// be rewritten, and [`Journal::sync`] does that once every batch staged is durable.
    pub fn has_room(&self) -> bool {
        self.len < self.rewrite_at && self.len <= self.reserved
    }

    /// Puts together a batch for the caller to write, which can be beside those staged before it.
    pub fn stage(&mut self, groups: impl IntoIterator<Item = (u64, Vec<Write>)>) -> Append {
        let start = Instant::now();
        let end = self.len;
        let at = end.next_multiple_of(PAGE as u64);
        self.len = at;
        let mut bytes = mark(self.id, at - self.synced, at - end);
        for (id, writes) in groups {
            for write in writes {
                self.write_one(&mut bytes, id, write);
            }
        }
        self.len += bytes.len() as u64;
        bytes.resize(bytes.len().next_multiple_of(PAGE), 0);
        if let Some(sample) = &mut self.sample {
            sample.appends += 1;
            sample.append += start.elapsed();
            sample.bytes += self.len - end;
        }
        Append {
            path: self.path.clone(),
            at,
            end: self.len,
            bytes,
            took: Duration::ZERO,
        }
    }

    /// `append` is durable, and so is every batch staged before it.
    pub fn appended(&mut self, append: &Append) {
        self.synced = append.end;
        if let Some(sample) = &mut self.sample {
            sample.record_sync(append.took);
        }
    }

    fn write_one(&mut self, frames: &mut Vec<u8>, id: u64, write: Write) {
        match write {
            Write::Entries(entries) => {
                for entry in entries {
                    let span = self.frame(frames, ENTRY, id, &entry);
                    let group = self.groups.entry(id).or_default();
                    let placed = group.entry(entry.index, span);
                    placed.expect("raft-rs appends after the snapshot, with no gap");
                }
            }
            Write::State(state) => {
                let span = self.frame(frames, STATE, id, &state);
                self.groups.entry(id).or_default().state = Some(span);
            }
            Write::Compact(metadata) => {
                let index = metadata.index;
                let span = self.frame(frames, COMPACT, id, &stored(metadata));
                let group = self.groups.entry(id).or_default();
                let covered = group.compact(index, span);
                covered.expect("the log holds what a snapshot covers");
                if let Some(sample) = &mut self.sample {
                    sample.compactions += 1;
                }
            }
            Write::Restore(snapshot) => {
                let span = self.frame(frames, RESTORE, id, &snapshot);
                let group = self.groups.entry(id).or_default();
                group.restore(snapshot.get_metadata().index, span);
            }
            Write::Install(metadata) => {
                let index = metadata.index;
                let span = self.frame(frames, BASE, id, &stored(metadata));
                let group = self.groups.entry(id).or_default();
                group.restore(index, span);
                group.minimum = index;
            }
        }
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

    #[cfg(any(test, feature = "faults"))]
    pub fn fail_next_write(&mut self) {
        // A write to a file open only for reading fails.
        self.file
            .reopen(File::open(&self.path).expect("the journal's file is there"));
    }

    /// The next file, for the caller to extend until it is ready and give back, once the journal
    /// has been written to enough to need one.
    pub fn start_next(&mut self) -> Option<Next> {
        if self.preparing || self.next.is_some() || self.len < RESERVE as u64 {
            return None;
        }
        self.preparing = true;
        Some(Next::new(self.path.with_extension("next")))
    }

    pub fn give_next(&mut self, next: Next) {
        assert!(next.is_ready(), "a rewrite relies on the zeros");
        self.preparing = false;
        self.next = Some(next);
    }

    /// Makes everything written so far durable. Rewrites the file instead, once it is more than
    /// twice what is live, and either at least `MIN_REWRITE` or out of zeros with the next file
    /// ready.
    pub fn sync(&mut self) -> Result<()> {
        let start = self.sample.as_ref().map(|_| Instant::now());
        self.change(Self::sync_or_rewrite)?;
        self.synced = self.len;
        if let (Some(sample), Some(start)) = (&mut self.sample, start) {
            sample.record_sync(start.elapsed());
        }
        Ok(())
    }

    fn sync_or_rewrite(&mut self) -> Result<()> {
        let full = self.len > self.reserved;
        if self.len >= self.rewrite_at || full && self.next.is_some() {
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
        if full {
            self.reserved = add_zeros(&self.file, self.len, RESERVE)?;
            return Ok(());
        }
        Ok(self.file.sync_data()?)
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

fn sync_dir(path: &Path) -> Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    File::open(dir.unwrap_or(Path::new(".")))?.sync_all()?;
    Ok(())
}
