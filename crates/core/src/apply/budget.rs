//! Money and room: checked at every level, then taken at every level.

use std::io;

use crate::budget::Short;
use crate::changes::Changes;
use crate::ids::{AgentRef, Money, Place, Time};
use crate::limits;
use crate::state;
use crate::tree;

/// How full a level is.
pub(super) struct Usage {
    level: Place,
    bytes: u64,
    limit: u64,
}

impl Changes<'_> {
    /// The innermost level that has less than `amount` left.
    pub(super) fn shortage(&self, agent: AgentRef, amount: Money) -> io::Result<Option<Short>> {
        for (level, head) in tree::levels(self, Place::Agent(agent))? {
            let (period, left) = head.budget().least_money(self.now);
            if left < amount {
                return Ok(Some(Short { level, period }));
            }
        }
        Ok(None)
    }

    pub(super) fn set_money_aside(&mut self, agent: AgentRef, amount: Money) -> io::Result<()> {
        let now = self.now;
        self.update_budgets(Place::Agent(agent), |budget| budget.set_aside(amount, now))
    }

    /// Spends `cost` of the money that was set aside at `since`, and gives back the rest.
    pub(super) fn spend(
        &mut self,
        agent: AgentRef,
        (aside, since): (Money, Time),
        cost: Money,
    ) -> io::Result<()> {
        self.update_budgets(Place::Agent(agent), |budget| {
            budget.spend(aside, since, cost);
        })
    }

    /// The bytes in use at each level from `place` on, the innermost first. An agent has a limit for
    /// its own rows too.
    pub(super) fn usage(&mut self, place: Place) -> io::Result<Vec<Usage>> {
        self.count_bytes()?;
        let mut usage = Vec::new();
        if let Place::Agent(agent) = place {
            usage.push(Usage {
                level: place,
                bytes: state::agent(self, agent)?.bytes,
                limit: limits::STATE,
            });
        }
        let levels = tree::levels(self, place)?;
        usage.extend(levels.iter().map(|(level, head)| Usage {
            level: *level,
            bytes: head.budget().bytes,
            limit: head.budget().limits.bytes,
        }));
        Ok(usage)
    }

    /// The innermost level where `place` has no room for `more` bytes.
    pub(super) fn crowded(&mut self, place: Place, more: u64) -> io::Result<Option<Place>> {
        let mut usage = self.usage(place)?.into_iter();
        let crowded = usage.find(|level| level.bytes.saturating_add(more) > level.limit);
        Ok(crowded.map(|usage| usage.level))
    }

    /// The innermost level around `place` that is over its limit and has grown since `before`. What
    /// is over a limit that was lowered may still shrink.
    pub(super) fn overgrown(
        &mut self,
        place: Place,
        before: &[Usage],
    ) -> io::Result<Option<Place>> {
        let after = self.usage(place)?;
        let mut levels = after.iter().zip(before);
        let overgrown = levels.find(|(after, before)| after.bytes > after.limit.max(before.bytes));
        Ok(overgrown.map(|(after, _)| after.level))
    }

    /// The innermost level from `place` on that can't take another agent.
    pub(super) fn full_of_agents(&self, place: Place) -> io::Result<Option<Place>> {
        let levels = tree::levels(self, place)?;
        let mut levels = levels.iter().map(|(level, head)| (level, head.budget()));
        let full = levels.find(|(_, budget)| budget.agents >= budget.limits.agents);
        Ok(full.map(|(level, _)| *level))
    }
}
