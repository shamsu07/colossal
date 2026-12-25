//! The gateways of one machine, which can die, freeze and come back.

use std::collections::BTreeMap;

use colossal_core::testing::{Deed, Dice, Provider};
use colossal_core::{Attempt, Evidence, GatewayId, Millis, Money, Time};
use colossal_node::Errand;

use crate::truth::Truth;

#[derive(Default)]
pub(crate) struct Gateways {
    /// None for the one that sends the calls that may repeat.
    living: BTreeMap<Option<GatewayId>, Gateway>,
}

#[derive(Default)]
struct Gateway {
    /// It stands still until then.
    frozen: u64,
    calls: BTreeMap<Attempt, Flight>,
}

struct Flight {
    errand: Errand,
    stage: Stage,
    /// When it goes on.
    at: u64,
    is_stopped: bool,
}

enum Stage {
    Leaving,
    Back(Evidence),
}

/// It never left.
const NOTHING: Evidence = Evidence::Failed {
    cost: Money::ZERO,
    pause: Millis(0),
};

impl Gateways {
    /// A gateway for `once` calls, if there is one.
    pub(crate) fn any(&self, dice: &mut Dice) -> Option<GatewayId> {
        let ids: Vec<_> = self.living.keys().copied().flatten().collect();
        (!ids.is_empty()).then(|| dice.pick(&ids))
    }

    pub(crate) fn start(&mut self, id: GatewayId) {
        self.living.insert(Some(id), Gateway::default());
    }

    pub(crate) fn send(&mut self, errand: Errand, at: u64) {
        if errand.gateway.is_none() {
            self.living.entry(None).or_default();
        }
        let gateway = self.living.get_mut(&errand.gateway).unwrap();
        let flight = Flight {
            stage: Stage::Leaving,
            at,
            is_stopped: false,
            errand,
        };
        let twice = gateway.calls.insert(flight.errand.attempt, flight);
        assert!(twice.is_none(), "an attempt is to be sent twice");
    }

    pub(crate) fn stop(&mut self, attempt: Attempt) {
        for gateway in self.living.values_mut() {
            if let Some(flight) = gateway.calls.get_mut(&attempt) {
                flight.is_stopped = true;
            }
        }
    }

    /// Whether a gateway for `once` calls has this one under way.
    pub(crate) fn have(&self, attempt: Attempt) -> bool {
        let once = self.living.iter().filter(|(id, _)| id.is_some());
        once.into_iter()
            .any(|(_, gateway)| gateway.calls.contains_key(&attempt))
    }

    pub(crate) fn freeze(&mut self, dice: &mut Dice, until: u64) {
        for gateway in self.living.values_mut() {
            if dice.roll(2) == 0 {
                gateway.frozen = until;
            }
        }
    }

    pub(crate) fn thaw(&mut self) {
        for gateway in self.living.values_mut() {
            gateway.frozen = 0;
        }
    }

    /// Kills one. Returns its id, and what it had under way.
    pub(crate) fn kill(&mut self, dice: &mut Dice) -> Option<(Option<GatewayId>, Vec<Attempt>)> {
        let ids: Vec<_> = self.living.keys().copied().collect();
        if ids.is_empty() {
            return None;
        }
        let id = dice.pick(&ids);
        let gateway = self.living.remove(&id)?;
        Some((id, gateway.calls.into_keys().collect()))
    }

    /// Lets time pass, and returns what the gateways have learnt. `clock` is their machine's.
    pub(crate) fn go_on(
        &mut self,
        (now, clock): (u64, Time),
        provider: &mut Provider,
        truth: &Truth,
        dice: &mut Dice,
    ) -> Vec<(Attempt, Evidence)> {
        let mut learnt = Vec::new();
        for gateway in self.living.values_mut() {
            if gateway.frozen > now {
                continue;
            }
            for flight in gateway.calls.values_mut().filter(|it| it.at <= now) {
                if matches!(flight.stage, Stage::Leaving) {
                    flight.leave(clock, provider, truth, dice);
                    let is_slow = dice.roll(20) == 0;
                    flight.at = now + dice.roll(if is_slow { 30_000 } else { 300 });
                }
            }
            let is_back = |_: &Attempt, flight: &mut Flight| {
                flight.at <= now && matches!(flight.stage, Stage::Back(_))
            };
            for (attempt, flight) in gateway.calls.extract_if(.., is_back) {
                if let Stage::Back(evidence) = flight.stage {
                    learnt.push((attempt, evidence));
                }
            }
        }
        learnt
    }
}

impl Flight {
    fn leave(&mut self, clock: Time, provider: &mut Provider, truth: &Truth, dice: &mut Dice) {
        let Errand {
            attempt,
            terms,
            deadline,
            ..
        } = self.errand;
        if self.is_stopped || deadline <= clock {
            self.stage = Stage::Back(NOTHING);
            return;
        }
        let deed = match dice.roll(4) {
            0 => dice.pick(&Deed::FAULTS),
            _ => Deed::Answers,
        };
        let payer = truth.payer(attempt);
        assert!(!truth.is_denied(attempt), "{attempt:?} goes out after all");
        self.stage = Stage::Back(provider.submit(attempt, payer, terms, deed));
    }
}
