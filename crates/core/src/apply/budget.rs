//! Money and room: checked at every level, then taken at every level.

use std::io;

use crate::boundary::{Boundary, Short};
use crate::changes::Changes;
use crate::error::Level;
use crate::ids::{AgentRef, BoundaryId, Money, Time};
use crate::limits;
use crate::rows::Key;
use crate::state;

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

    /// The innermost level where `agent` has no room for `more` bytes.
    pub(super) fn crowded(&mut self, agent: AgentRef, more: u64) -> io::Result<Option<Level>> {
        self.count_bytes()?;
        let head = state::agent(self, agent)?;
        if head.bytes.saturating_add(more) > limits::STATE {
            return Ok(Some(Level::Agent));
        }
        for (level, boundary) in state::levels(self, head.boundary)? {
            if boundary.bytes.saturating_add(more) > boundary.limits.bytes {
                return Ok(Some(Level::Boundary(level)));
            }
        }
        Ok(None)
    }
}
