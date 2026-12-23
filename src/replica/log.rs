//! The log as raft-rs reads it: the snapshot it starts from and the entries after it, as the
//! journal holds them once the replica's writes are durable.

use std::collections::VecDeque;
use std::mem;
use std::sync::Arc;

use raft::eraftpb::{Entry, Snapshot};
use raft::{GetEntriesContext, RaftState, Storage, StorageError};

pub(super) struct Log {
    /// As the journal held it when the replica opened, which is the only time raft-rs reads it.
    pub(super) state: RaftState,
    pub(super) snapshot: Snapshot,
    /// The index and term of the last entry no longer in memory.
    pub(super) freed: (u64, u64),
    /// What each compaction trimmed, until the next one starts and no follower needs it. One that is
    /// behind by less catches up from these rather than from a copy of the whole store.
    trimmed: VecDeque<Arc<Vec<Entry>>>,
    /// What the data of those entries adds up to.
    pub(super) trimmed_bytes: usize,
    /// The first entries after the snapshot, while a checkpoint shares them.
    covered: Arc<Vec<Entry>>,
    /// The entries after those.
    entries: Vec<Entry>,
    /// What the data of the entries after the snapshot adds up to.
    pub(super) bytes: usize,
}

/// See [`Replica::cover`](super::Replica::cover).
pub(crate) struct Covered {
    pub(crate) entries: Arc<Vec<Entry>>,
    /// What the log has no more use for. Freeing it takes milliseconds.
    pub(crate) unused: Vec<Arc<Vec<Entry>>>,
}

fn bytes(entries: &[Entry]) -> usize {
    entries.iter().map(|entry| entry.data.len()).sum()
}

impl Log {
    pub(super) fn new(state: RaftState, snapshot: Snapshot, entries: Vec<Entry>) -> Self {
        let covered = snapshot.get_metadata();
        Self {
            state,
            bytes: bytes(&entries),
            freed: (covered.index, covered.term),
            snapshot,
            trimmed: VecDeque::new(),
            trimmed_bytes: 0,
            covered: Arc::default(),
            entries,
        }
    }

    /// The first entry after the snapshot.
    pub(super) fn first(&self) -> u64 {
        self.snapshot.get_metadata().index + 1
    }

    /// Where entry `index` is, or would go, in `entries`.
    fn position(&self, index: u64) -> usize {
        let position = index.checked_sub(self.first() + self.covered.len() as u64);
        let position = position.and_then(|position| usize::try_from(position).ok());
        position.expect("raft-rs replaces only entries it hasn't applied")
    }

    pub(super) fn append(&mut self, entries: &[Entry]) {
        if let Some(first) = entries.first() {
            let replaced = self.entries.drain(self.position(first.index)..);
            self.bytes -= replaced.map(|entry| entry.data.len()).sum::<usize>();
            self.bytes += bytes(entries);
            self.entries.extend_from_slice(entries);
        }
    }

    /// See [`Replica::cover`](super::Replica::cover). No one needs the entries through `unneeded`.
    pub(super) fn cover(&mut self, index: u64, unneeded: u64) -> Covered {
        let rest = self.entries.split_off(self.position(index + 1));
        self.covered = Arc::new(mem::replace(&mut self.entries, rest));
        let mut unused = Vec::new();
        while let Some(last) = self.trimmed.front().and_then(|entries| entries.last())
            && last.index <= unneeded
        {
            self.freed = (last.index, last.term);
            unused.extend(self.trimmed.pop_front());
        }
        self.trimmed_bytes -= unused.iter().map(|entries| bytes(entries)).sum::<usize>();
        Covered {
            entries: self.covered.clone(),
            unused,
        }
    }

    /// Replaces the entries last covered with `snapshot`.
    pub(super) fn compact(&mut self, snapshot: Snapshot) {
        let trimmed = mem::take(&mut self.covered);
        self.trimmed_bytes += bytes(&trimmed);
        self.bytes -= bytes(&trimmed);
        self.trimmed.push_back(trimmed);
        self.snapshot = snapshot;
    }

    /// The entries still in memory from `index` on.
    fn from(&self, index: u64) -> raft::Result<impl Iterator<Item = &Entry>> {
        let position = index.checked_sub(self.freed.0 + 1);
        let position = position.ok_or(raft::Error::Store(StorageError::Compacted))?;
        let position = usize::try_from(position).expect("the log fits in memory");
        let trimmed = self.trimmed.iter().flat_map(|entries| entries.iter());
        let entries = trimmed.chain(&*self.covered);
        Ok(entries.chain(&self.entries).skip(position))
    }

    pub(super) fn restore(&mut self, snapshot: Snapshot) {
        *self = Self::new(self.state.clone(), snapshot, Vec::new());
    }
}

impl Storage for Log {
    fn initial_state(&self) -> raft::Result<RaftState> {
        Ok(self.state.clone())
    }

    fn entries(
        &self,
        low: u64,
        high: u64,
        max_size: impl Into<Option<u64>>,
        _: GetEntriesContext,
    ) -> raft::Result<Vec<Entry>> {
        let len = usize::try_from(high - low).expect("the log fits in memory");
        // A lagging follower can ask for the entire tail. Clone only the prefix that
        // fits, always including the first entry so a large record can make progress.
        let mut left = max_size.into().unwrap_or(u64::MAX);
        let mut entries = Vec::new();
        for entry in self.from(low)?.take(len) {
            let size = prost::Message::encoded_len(entry) as u64;
            if !entries.is_empty() && size > left {
                break;
            }
            left = left.saturating_sub(size);
            entries.push(entry.clone());
        }
        Ok(entries)
    }

    fn term(&self, index: u64) -> raft::Result<u64> {
        if index == self.freed.0 {
            return Ok(self.freed.1);
        }
        let entry = self.from(index)?.next();
        entry
            .map(|entry| entry.term)
            .ok_or(raft::Error::Store(StorageError::Unavailable))
    }

    fn first_index(&self) -> raft::Result<u64> {
        Ok(self.freed.0 + 1)
    }

    fn last_index(&self) -> raft::Result<u64> {
        let entries = self.covered.len() + self.entries.len();
        Ok(self.snapshot.get_metadata().index + entries as u64)
    }

    fn snapshot(&self, request_index: u64, _: u64) -> raft::Result<Snapshot> {
        if self.snapshot.get_metadata().index < request_index {
            return Err(raft::Error::Store(
                StorageError::SnapshotTemporarilyUnavailable,
            ));
        }
        Ok(self.snapshot.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_reads_match_raft_even_at_entry_boundaries() {
        let entries = (1..=5).map(|index| Entry {
            index,
            term: 2,
            data: vec![7; 113],
            ..Entry::default()
        });
        let entries: Vec<_> = entries.collect();
        let log = Log::new(RaftState::default(), Snapshot::default(), entries.clone());
        for limit in (0..=630).map(Some).chain([None, Some(u64::MAX)]) {
            let mut expected = entries.clone();
            raft::util::limit_size(&mut expected, limit);
            let read = log.entries(1, 6, limit, GetEntriesContext::empty(false));
            assert_eq!(read.unwrap(), expected);
        }
    }
}
