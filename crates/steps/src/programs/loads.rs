//! Whose program is loaded next. That can take many seconds, and what comes of it is in the node's memory
//! until it is saved, so only a few are out at once.

use std::collections::{BTreeMap, VecDeque};

use colossal_core::Prefix;
use colossal_worker::Job;

use super::MakingId;

/// Each may give the node 256 MB.
const MOST: usize = 4;

pub(super) struct Loads {
    most: usize,
    /// In the order in which they came.
    waiting: VecDeque<Load>,
    out: BTreeMap<MakingId, Prefix>,
}

pub(super) struct Load {
    pub(super) id: MakingId,
    /// Whose program it is.
    pub(super) of: Prefix,
    pub(super) job: Job,
}

impl Loads {
    /// The pool has four places for each processor, half of which stay free for steps.
    pub(super) fn new(processors: usize) -> Self {
        Self {
            most: MOST.min(2 * processors),
            waiting: VecDeque::new(),
            out: BTreeMap::new(),
        }
    }

    pub(super) fn push(&mut self, load: Load) {
        self.waiting.push_back(load);
    }

    /// Takes one of the client that has the fewest out, and of the one of its customers that has the
    /// fewest. No client gets more than half of all, so another finds room at once. It is out until it
    /// [ends](Self::end).
    pub(super) fn next(&mut self) -> Option<(MakingId, Job)> {
        if self.out.len() >= self.most {
            return None;
        }
        let of_client = |of: Prefix| self.out.values().filter(move |it| it.client == of.client);
        let ranks = self.waiting.iter().enumerate().map(|(place, load)| {
            let of_customer = of_client(load.of).filter(|it| **it == load.of);
            (of_client(load.of).count(), of_customer.count(), place)
        });
        let (of_client, _, place) = ranks.min()?;
        if of_client >= self.most.div_ceil(2) {
            return None;
        }
        let Load { id, of, job } = self.waiting.remove(place)?;
        self.out.insert(id, of);
        Some((id, job))
    }

    pub(super) fn end(&mut self, id: MakingId) {
        self.out.remove(&id);
    }
}
