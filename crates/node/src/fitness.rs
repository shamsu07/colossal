//! Which machine should lead. One that can't do a leader's work keeps its copy of the log, but
//! leaves the lead to another, as long as there is one that can.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ids::NodeId;

/// Whether a machine can do a leader's work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fitness {
    Fit,
    /// Its workers fail even at a program of ours.
    Sick,
    /// Its disk has no room for new work, however its workers are.
    Full,
    /// It is about to end.
    Leaving,
    /// It began with an empty disk, and gets everything from the others.
    Filling,
}

/// How many ticks a machine's word that it isn't fit counts. It says so more often than that.
const COUNTS: u64 = 30;
/// How many ticks the lead gets to move before the next machine is tried.
const TRY: u64 = 20;

/// What is known of all machines' fitness. Whoever says nothing is fit.
pub(crate) struct Fitnesses {
    pub(crate) own: Fitness,
    /// The others that aren't fit, and until which tick that counts.
    others: BTreeMap<NodeId, (Fitness, u64)>,
    /// From which tick on whoever isn't fit has said so, if this machine leads.
    known: u64,
    /// When to try next to hand the lead over.
    next: u64,
    tries: usize,
}

impl Fitnesses {
    pub(crate) fn new() -> Self {
        Self {
            own: Fitness::Fit,
            others: BTreeMap::new(),
            known: 0,
            next: 0,
            tries: 0,
        }
    }

    /// Another machine says how it is.
    pub(crate) fn hear(&mut self, from: NodeId, fitness: Fitness, tick: u64) {
        self.others.insert(from, (fitness, tick + COUNTS));
    }

    /// Whether so many machines have room for what new work leaves behind. This one has to, and so
    /// do enough others for a majority, since the rest may stop.
    pub(crate) fn have_room(&self, machines: usize, tick: u64) -> bool {
        let is_full =
            |(fitness, until): &&(Fitness, u64)| *fitness == Fitness::Full && *until > tick;
        let full = self.others.values().filter(is_full).count();
        self.own != Fitness::Full && full * 2 < machines
    }

    /// This machine leads from now on, and knows by this tick who isn't fit.
    pub(crate) fn begin_lead(&mut self, known: u64) {
        self.known = known;
        self.next = known;
    }

    /// How another machine is, if this one leads and knows by now.
    pub(crate) fn of(&self, other: NodeId, tick: u64) -> Option<Fitness> {
        let said = self.others.get(&other).filter(|(_, until)| *until > tick);
        let fitness = said.map_or(Fitness::Fit, |(fitness, _)| *fitness);
        (tick >= self.known).then_some(fitness)
    }

    /// Who should lead in the place of this machine, if it is time to try that.
    pub(crate) fn successor(
        &mut self,
        others: impl Iterator<Item = NodeId>,
        tick: u64,
    ) -> Option<NodeId> {
        self.others.retain(|_, (_, until)| *until > tick);
        if self.own == Fitness::Fit || tick < self.next {
            return None;
        }
        let is_fit = |id: &NodeId| {
            let known = self.others.get(id);
            known.is_none_or(|(fitness, _)| *fitness == Fitness::Fit)
        };
        let fit: Vec<_> = others.filter(is_fit).collect();
        // One of them may be away, so each gets its turn.
        let turn = self.tries.checked_rem(fit.len())?;
        self.tries += 1;
        self.next = tick + TRY;
        Some(fit[turn])
    }
}
