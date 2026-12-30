//! For tests: a node whose disk can lose its power at any point.

use std::mem;
use std::path::Path;

use colossal_core::{Attempt, Entry, RecordNumber};
use colossal_store::Store;
use colossal_store::faults::SimulatedDisk;

use crate::chore::{Chore, Kind};
use crate::log::Log;
use crate::newcomer::Standing;
use crate::node::{Config, Node};
use crate::{Error, Result};

impl Node {
    /// As [`Node::open`], with the state on a simulated disk. The log is in the directory all the
    /// same.
    pub fn open_simulated(directory: &Path, disk: &SimulatedDisk, config: Config) -> Result<Self> {
        let memory = config.memory;
        Self::open_with(directory, config, |log| {
            Store::open_simulated(disk, log, memory)
        })
    }

    /// The entries that were applied since the last call.
    pub fn take_history(&mut self) -> Vec<Entry> {
        mem::take(&mut self.state.history)
    }

    /// The last record that is applied here.
    pub fn applied(&self) -> RecordNumber {
        self.state.store.applied()
    }

    /// Whether this machine is being filled and could go on with this other one alone, because the
    /// disk of one of the two has all that this one may have promised to keep.
    pub fn can_go_on_with(&self, other: &Self) -> bool {
        let Standing::Filling(through) = self.standing else {
            return false;
        };
        let has_all = |log: &Log| log.has_durable(log.batches()) && log.last() >= through;
        has_all(&self.log) || has_all(&other.log)
    }

    /// Whether this machine's disk has all of its log, and the other's log ends earlier.
    pub fn has_saved_more_than(&self, other: &Self) -> bool {
        self.log.has_durable(self.log.batches()) && self.log.last() > other.log.last()
    }

    /// The `once` calls whose end this machine knows, and the log lacks.
    pub fn unsaved(&self) -> impl Iterator<Item = Attempt> {
        self.claimed.unsaved()
    }

    /// Checks what always holds for a leader's work.
    pub fn check(&self) -> Result<()> {
        let work = self.lead.as_ref().and_then(|lead| lead.work.as_ref());
        Ok(work.map_or(Ok(()), |work| work.check(self.rows()))?)
    }
}

impl Chore {
    /// Does what a power cut may leave of a batch for the journal: those sectors that `is_kept`
    /// says. Of any other chore, nothing is done.
    pub fn lose_power(self, is_kept: impl FnMut() -> bool) -> Result<()> {
        match self.0 {
            Kind::Append(_, append) => append.tear(is_kept).map_err(Error::from),
            Kind::Rewrite(..)
            | Kind::Extend(_)
            | Kind::Checkpoint(..)
            | Kind::Shrink(..)
            | Kind::Free(..)
            | Kind::Read(..)
            | Kind::Take(..) => Ok(()),
        }
    }

    /// What it is.
    pub fn name(&self) -> &'static str {
        self.0.name()
    }

    /// Whether it is a batch for the journal.
    pub fn is_batch(&self) -> bool {
        matches!(self.0, Kind::Append(..) | Kind::Rewrite(..))
    }
}
