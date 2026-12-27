//! The claims on their way through the log. Nobody says so if one never lands.

use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};

use colossal_core::{Attempt, CallState, GatewayId, Rows};

use super::rows::state;

/// Whoever is named in one gets its call and loses it if it dies, so calls that can't leave soon
/// aren't claimed.
const MOST: usize = 256;
/// One that takes longer may have been refused.
const LATE: Duration = Duration::from_secs(1);
/// And one that takes this long went with the lead.
const LOST: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
pub(super) struct Claims(BTreeMap<Attempt, Claim>);

#[derive(Debug)]
struct Claim {
    gateway: GatewayId,
    since: Instant,
}

impl Claims {
    pub(super) fn has_room(&self) -> bool {
        self.0.len() < MOST
    }

    pub(super) fn add(&mut self, attempt: Attempt, gateway: GatewayId) {
        let since = Instant::now();
        self.0.insert(attempt, Claim { gateway, since });
    }

    pub(super) fn remove(&mut self, attempt: Attempt) {
        self.0.remove(&attempt);
    }

    pub(super) fn has_one_for(&self, gateway: GatewayId) -> bool {
        self.0.values().any(|claim| claim.gateway == gateway)
    }

    /// Forgets those that will never land.
    pub(super) fn tidy(&mut self, rows: &dyn Rows) -> io::Result<()> {
        let mut gone = Vec::new();
        for (attempt, claim) in &self.0 {
            let age = claim.since.elapsed();
            if age >= LOST || age >= LATE && !may_land(state(rows, *attempt)?) {
                gone.push(*attempt);
            }
        }
        for attempt in gone {
            self.0.remove(&attempt);
        }
        Ok(())
    }
}

/// It may have landed just now, and the node is about to say so.
fn may_land(state: Option<CallState>) -> bool {
    match state {
        Some(CallState::Ready { .. } | CallState::Claimed { .. }) => true,
        Some(
            CallState::Asking
            | CallState::Sent { .. }
            | CallState::Paused { .. }
            | CallState::Unknown { .. },
        )
        | None => false,
    }
}
