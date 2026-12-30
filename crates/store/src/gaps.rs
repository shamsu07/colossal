//! Where nothing is left between two rows. A row on disk that is deleted leaves a note until the next
//! checkpoint, and whoever works through many rows from the first on would step over all notes again
//! each time: the tasks, the members of a boundary that goes, the rows of an agent that ended.

use std::collections::BTreeMap;
use std::ops::Bound;

use colossal_core::Key;

/// No two overlap. They are only a help, so any of them may be forgotten.
#[derive(Debug, Default)]
pub(crate) struct Gaps(BTreeMap<Key, Key>);

impl Gaps {
    /// More would cost more than they save.
    const MOST: usize = 1_000;

    /// The end of the gap that this key is in.
    pub(crate) fn end(&self, key: &Key) -> Option<&Key> {
        self.around(key).map(|(_, end)| end)
    }

    /// Notes that no row has a key from `start` on and before `end`.
    pub(crate) fn add(&mut self, start: &Key, end: &Key) {
        let start = self.around(start).map_or(start, |(start, _)| start).clone();
        let inside = (Bound::Included(&start), Bound::Included(end));
        let mut end = end.clone();
        let inside: Vec<Key> = self.0.range(inside).map(|(key, _)| key.clone()).collect();
        for key in inside {
            end = end.max(self.0.remove(&key).expect("it was just found"));
        }
        if self.0.len() >= Self::MOST {
            self.0.clear();
        }
        self.0.insert(start, end);
    }

    /// There is a row with this key now.
    pub(crate) fn fill(&mut self, key: &Key) {
        let Some(start) = self.around(key).map(|(start, _)| start.clone()) else {
            return;
        };
        if start == *key {
            self.0.remove(key);
        } else {
            self.0.insert(start, key.clone());
        }
    }

    fn around(&self, key: &Key) -> Option<(&Key, &Key)> {
        let before = self.0.range(..=key).next_back();
        before.filter(|(_, end)| key < *end)
    }
}
