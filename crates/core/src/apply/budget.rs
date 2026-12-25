//! Money and room: checked at every level, then taken at every level.

use std::io;

use crate::boundary::{Boundary, Short};
use crate::changes::Changes;
use crate::error::Level;
use crate::ids::{AgentRef, BoundaryId, Money, Time};
use crate::limits;
use crate::rows::Key;
use crate::state;

/// How full a level is.
pub(super) struct Usage {
    level: Level,
    bytes: u64,
    limit: u64,
}

impl Changes<'_> {
    /// The innermost level that has less than `amount` left.
    pub(super) fn shortage(
        &self,
        boundary: BoundaryId,
        amount: Money,
    ) -> io::Result<Option<Short>> {
        for (level, boundary) in state::levels(self, boundary)? {
            let (period, left) = boundary.least_money(self.now);
            if left < amount {
                return Ok(Some(Short { level, period }));
            }
        }
        Ok(None)
    }

    pub(super) fn set_money_aside(
        &mut self,
        boundary: BoundaryId,
        amount: Money,
    ) -> io::Result<()> {
        let now = self.now;
        for (level, _) in state::levels(self, boundary)? {
            self.update(Key::Boundary(level), |boundary: &mut Boundary| {
                boundary.set_aside(amount, now);
            })?;
        }
        Ok(())
    }

    /// Spends `cost` of the money that was set aside at `since`, and gives back the rest.
    pub(super) fn spend(
        &mut self,
        boundary: BoundaryId,
        (aside, since): (Money, Time),
        cost: Money,
    ) -> io::Result<()> {
        for (level, _) in state::levels(self, boundary)? {
            self.update(Key::Boundary(level), |boundary: &mut Boundary| {
                boundary.spend(aside, since, cost);
            })?;
        }
        Ok(())
    }

    /// The bytes in use at each level around `agent`, the innermost first.
    pub(super) fn usage(&mut self, agent: AgentRef) -> io::Result<Vec<Usage>> {
        self.count_bytes()?;
        let head = state::agent(self, agent)?;
        let mut usage = vec![Usage {
            level: Level::Agent,
            bytes: head.bytes,
            limit: limits::STATE,
        }];
        let levels = state::levels(self, head.boundary)?;
        usage.extend(levels.into_iter().map(|(level, boundary)| Usage {
            level: Level::Boundary(level),
            bytes: boundary.bytes,
            limit: boundary.limits.bytes,
        }));
        Ok(usage)
    }

    /// The innermost level where `agent` has no room for `more` bytes.
    pub(super) fn crowded(&mut self, agent: AgentRef, more: u64) -> io::Result<Option<Level>> {
        let mut usage = self.usage(agent)?.into_iter();
        let crowded = usage.find(|level| level.bytes.saturating_add(more) > level.limit);
        Ok(crowded.map(|usage| usage.level))
    }

    /// The innermost level around `agent` that is over its limit and has grown since `before`. What
    /// is over a limit that was lowered may still shrink.
    pub(super) fn overgrown(
        &mut self,
        agent: AgentRef,
        before: &[Usage],
    ) -> io::Result<Option<Level>> {
        let after = self.usage(agent)?;
        let mut levels = after.iter().zip(before);
        let overgrown = levels.find(|(after, before)| after.bytes > after.limit.max(before.bytes));
        Ok(overgrown.map(|(after, _)| after.level))
    }
}
