//! Which machine should lead. One that can't do a leader's work keeps its copy of the log, but
//! leaves the lead to another, as long as there is one that can.

use std::collections::BTreeMap;

use crate::ids::NodeId;

/// Whether a machine can do a leader's work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fitness {
    Fit,
    /// Its workers fail even at a program of ours.
    Sick,
}

/// How many ticks a machine's word that it isn't fit counts. It says so more often than that.
const COUNTS: u64 = 30;
/// How many ticks the lead gets to move before the next machine is tried.
const TRY: u64 = 20;

/// What is known of all machines' fitness. Whoever says nothing is fit.
pub(crate) struct Fitnesses {
    pub(crate) own: Fitness,
    /// Until which tick another machine isn't fit.
    unfit: BTreeMap<NodeId, u64>,
    /// When to try next to hand the lead over.
    next: u64,
    tries: usize,
}

impl Fitnesses {
    pub(crate) fn new() -> Self {
        Self {
            own: Fitness::Fit,
            unfit: BTreeMap::new(),
            next: 0,
            tries: 0,
        }
    }

    /// Another machine says that it isn't fit.
    pub(crate) fn hear(&mut self, from: NodeId, tick: u64) {
        self.unfit.insert(from, tick + COUNTS);
    }

    /// This machine leads from now on, and knows by this tick who isn't fit.
    pub(crate) fn begin_lead(&mut self, known: u64) {
        self.next = known;
    }

    /// Who should lead in the place of this machine, if it is time to try that.
    pub(crate) fn successor(
        &mut self,
        others: impl Iterator<Item = NodeId>,
        tick: u64,
    ) -> Option<NodeId> {
        self.unfit.retain(|_, until| *until > tick);
        if self.own == Fitness::Fit || tick < self.next {
            return None;
        }
        let fit: Vec<_> = others.filter(|id| !self.unfit.contains_key(id)).collect();
        // One of them may be away, so each gets its turn.
        let turn = self.tries.checked_rem(fit.len())?;
        self.tries += 1;
        self.next = tick + TRY;
        Some(fit[turn])
    }
}
