//! What the log starts from, and trimming what a snapshot of the state covers.

use raft::Storage as _;
use raft::eraftpb::{Snapshot, SnapshotMetadata};

use super::{Covered, Replica};
use crate::Result;
use crate::journal::Write;

/// How much a leader keeps in memory for a follower that is being sent a snapshot. A partition that
/// logs more than this meanwhile sends another.
pub(super) const MAX_TRIMMED: usize = 256 << 20;

impl Replica {
    /// The snapshot the log starts from: the last entry it covers, and the state through it.
    pub fn snapshot(&self) -> (u64, &[u8]) {
        let snapshot = &self.node.store().snapshot;
        (snapshot.get_metadata().index, &snapshot.data)
    }

    /// The last entry covered by the snapshot that the log would start from after a crash.
    pub fn durable_start(&self) -> u64 {
        self.start
    }

    /// Whether the entries after the snapshot have outgrown it, so that taking another is worth
    /// its cost.
    pub fn wants_snapshot(&self, floor: usize) -> bool {
        let log = self.node.store();
        log.bytes >= log.snapshot.data.len().max(floor)
    }

    pub fn log_bytes(&self) -> usize {
        self.node.store().bytes
    }

    /// The entries that a snapshot through `index` covers, which this replica has applied. raft-rs
    /// may read entries after what it has applied again. Compacting then trims them.
    pub fn cover(&mut self, index: u64) -> Covered {
        let unneeded = self.unneeded();
        self.node.mut_store().cover(index, unneeded)
    }

    /// The last of the trimmed entries that every follower has. The copy of a large partition takes
    /// longer than the log does to outgrow its snapshot. Without what compactions trim meanwhile, a
    /// follower would need another copy, and never catch up.
    fn unneeded(&mut self) -> u64 {
        let leads = self.is_leader();
        let log = self.node.store();
        let start = log.first() - 1;
        let peers = self.node.raft.prs();
        self.recovering.retain(|&id, reached| {
            let matched = peers.get(id).map_or(0, |peer| peer.matched);
            *reached = matched.max(*reached);
            leads && *reached >= log.freed.0 && matched < start
        });
        if log.trimmed_bytes >= MAX_TRIMMED {
            return start;
        }
        self.recovering.values().copied().min().unwrap_or(start)
    }

    /// Replaces the entries through `index`, the last ones covered, with `state`: what they built.
    pub fn compact(&mut self, index: u64, state: Vec<u8>) -> Result<()> {
        let log = self.node.store();
        let metadata = SnapshotMetadata {
            conf_state: Some(log.state.conf_state.clone()),
            index,
            term: log.term(index)?,
        };
        self.writes.push(Write::Compact(metadata.clone()));
        self.node.mut_store().compact(Snapshot {
            data: state,
            metadata: Some(metadata),
        });
        Ok(())
    }
}
