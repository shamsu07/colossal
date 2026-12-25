//! Calls: sending those that may repeat, having the others claimed, and saying which are lost.

use std::io;

use colossal_core::{Attempt, Evidence, GatewayId, Millis, Money, Record, Rows};

use super::Work;
use crate::action::Action;
use crate::rows;

/// What became of an attempt that surely never went out.
pub(crate) const NEVER_LEFT: Evidence = Evidence::Failed {
    cost: Money::ZERO,
    pause: Millis(0),
};

impl Work {
    /// An attempt that was there before this leader. If it may repeat, whoever sent it leads no
    /// more. If not, it is its gateway's as long as that one lives.
    pub(super) fn find(&mut self, rows: &dyn Rows, attempt: Attempt) -> io::Result<()> {
        match rows::claimed_by(rows, attempt)? {
            Some(gateway) => self.watch(gateway, attempt),
            None => self.lose(attempt),
        }
        Ok(())
    }

    fn lose(&mut self, attempt: Attempt) {
        let evidence = Evidence::Lost;
        self.records.push(Record::Settle { attempt, evidence });
    }

    fn watch(&mut self, gateway: GatewayId, attempt: Attempt) {
        self.claimed.entry(gateway).or_default().insert(attempt);
    }

    /// The caller chose this gateway, which is the machine's own and lives. The call may be over by
    /// now.
    pub(crate) fn claim(
        &mut self,
        rows: &dyn Rows,
        attempt: Attempt,
        gateway: GatewayId,
    ) -> io::Result<()> {
        if rows::is_ready(rows, attempt)? {
            self.records.push(Record::Claim { attempt, gateway });
        }
        Ok(())
    }

    /// The caller chose a gateway that has ended since.
    pub(crate) fn choose_again(&mut self, rows: &dyn Rows, attempt: Attempt) -> io::Result<()> {
        if rows::is_ready(rows, attempt)? {
            self.actions.push(Action::Claim(attempt));
        }
        Ok(())
    }

    /// Money was set aside for this attempt, or a gateway was allowed to send it. In that case its
    /// machine does so, whoever leads.
    pub(super) fn send(&mut self, rows: &dyn Rows, attempt: Attempt) -> io::Result<()> {
        if let Some(gateway) = rows::claimed_by(rows, attempt)? {
            self.watch(gateway, attempt);
            return Ok(());
        }
        let errand = rows::errand(rows, attempt, None)?;
        self.out.insert(attempt);
        self.actions.push(Action::Call(errand));
        Ok(())
    }

    /// Nobody waits for the attempt any more. The machine of its gateway sees to a `once` call.
    pub(super) fn stop(&mut self, rows: &dyn Rows, attempt: Attempt) -> io::Result<()> {
        if self.out.contains(&attempt) {
            self.actions.push(Action::Stop(attempt));
        } else if rows::claimed_by(rows, attempt)?.is_none() {
            // The tick that would have sent it again also ended its wait.
            self.settle(attempt, NEVER_LEFT);
        }
        Ok(())
    }

    /// What became of an attempt that this leader sent.
    pub(crate) fn settled(&mut self, attempt: Attempt, evidence: Evidence) {
        if self.out.remove(&attempt) {
            self.settle(attempt, evidence);
        }
    }

    /// What became of an attempt, from a gateway that may know.
    pub(crate) fn settle(&mut self, attempt: Attempt, evidence: Evidence) {
        self.records.push(Record::Settle { attempt, evidence });
    }

    /// The gateways whose machines have to be asked whether they are gone.
    pub(crate) fn gateways(&self) -> impl Iterator<Item = GatewayId> {
        self.claimed.keys().copied()
    }

    /// The gateway's own machine says that it ended, and that no evidence of it is left.
    pub(crate) fn gone(&mut self, gateway: GatewayId) {
        for attempt in self.claimed.remove(&gateway).unwrap_or_default() {
            self.lose(attempt);
        }
    }

    pub(super) fn watch_no_more(&mut self, rows: &dyn Rows, attempt: Attempt) -> io::Result<()> {
        if rows::claimed_by(rows, attempt)?.is_none() {
            self.claimed.retain(|_, attempts| {
                attempts.remove(&attempt);
                !attempts.is_empty()
            });
        }
        Ok(())
    }
}
