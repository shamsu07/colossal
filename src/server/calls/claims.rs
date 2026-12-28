//! The claims on their way through the log. Nobody says so if one never lands.

use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};

use colossal_core::{Attempt, CallState, GatewayId, Rows};

use super::rows::state;

/// Whoever is named in one gets its call and loses it if it dies, so calls that can't leave soon
/// aren't claimed.
const MOST: usize = 256;
/// Of one client. Whoever pauses a boundary at the right moment has claims that never land.
const MOST_OF_CLIENT: usize = MOST / 2;
const MOST_OF_CUSTOMER: usize = MOST / 4;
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
    pub(super) fn has_room_for(&self, attempt: Attempt) -> bool {
        let prefix = |attempt: &Attempt| attempt.call.agent.id.prefix();
        let own = prefix(&attempt);
        let of_client = self.0.keys().map(prefix);
        let of_client = of_client.filter(|other| other.client == own.client);
        let of_customer = of_client.clone().filter(|other| *other == own);
        self.0.len() < MOST
            && of_client.count() < MOST_OF_CLIENT
            && of_customer.count() < MOST_OF_CUSTOMER
    }

    pub(super) fn add(&mut self, attempt: Attempt, gateway: GatewayId) {
        let since = Instant::now();
        self.0.insert(attempt, Claim { gateway, since });
    }

    pub(super) fn remove(&mut self, attempt: Attempt) {
        self.0.remove(&attempt);
    }

    pub(super) fn has_one_for(&self, gateway: GatewayId) -> bool {
        self.gateways().any(|named| named == gateway)
    }

    pub(super) fn gateways(&self) -> impl Iterator<Item = GatewayId> {
        self.0.values().map(|claim| claim.gateway)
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

#[cfg(test)]
mod tests {
    use colossal_core::{
        AgentId, AgentRef, CallName, EffectId, RecordNumber, StepNumber, TurnNumber,
    };

    use super::*;

    fn attempt(client: u32, customer: u32, number: u32) -> Attempt {
        let numbers = u128::from(client) << 96 | u128::from(customer) << 64;
        let agent = AgentRef {
            id: AgentId(numbers),
            birth: RecordNumber(1),
        };
        let effect = EffectId {
            turn: TurnNumber(1),
            step: StepNumber(1),
            place: 0,
        };
        let call = CallName { agent, effect };
        Attempt { call, number }
    }

    /// Adds as many as there is room for, and tells how many that were.
    fn fill(claims: &mut Claims, client: u32, customer: u32) -> usize {
        let before = claims.0.len();
        for number in 0..1_000 {
            let attempt = attempt(client, customer, number);
            if claims.has_room_for(attempt) {
                claims.add(attempt, GatewayId(1));
            }
        }
        claims.0.len() - before
    }

    #[test]
    fn claims_that_never_land_leave_room_for_those_of_others() {
        let mut claims = Claims::default();
        let of_one_client = [1, 2, 3, 4].map(|customer| fill(&mut claims, 1, customer));
        assert_eq!(of_one_client, [MOST / 4, MOST / 4, 0, 0]);
        assert_eq!(fill(&mut claims, 2, 1), MOST / 4);
        claims.remove(attempt(1, 1, 0));
        assert_eq!(fill(&mut claims, 1, 3), 1);
    }
}
