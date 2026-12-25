//! The `once` calls that this machine's gateways may send, whoever leads.
//!
//! A gateway sends a call when its own machine applies the claim that names it, which happens once.
//! What became of it is kept here until the log has it: if another machine leads by then, it is
//! told, as often as it takes. So a leader may take a call for lost only when this machine says
//! that the gateway [is gone](Claimed::is_gone).

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use colossal_core::{Attempt, Evidence, GatewayId, Millis, Money, Rows, Task, Time, tasks};

use crate::action::Action;
use crate::ids::NodeId;
use crate::rows;
use crate::work::News;

#[derive(Debug)]
pub(crate) struct Claimed {
    machine: NodeId,
    /// Those that live, as far as this machine knows. A frozen one does.
    gateways: BTreeSet<GatewayId>,
    calls: BTreeMap<Attempt, Claim>,
}

#[derive(Debug)]
struct Claim {
    gateway: GatewayId,
    state: State,
}

#[derive(Debug)]
enum State {
    Out,
    /// The log doesn't have it yet.
    Settled(Evidence),
}

/// It never left.
const NEVER_LEFT: Evidence = Evidence::Failed {
    cost: Money::ZERO,
    pause: Millis(0),
};

impl Claimed {
    pub(crate) fn new(machine: NodeId) -> Self {
        Self {
            machine,
            gateways: BTreeSet::new(),
            calls: BTreeMap::new(),
        }
    }

    pub(crate) fn started(&mut self, gateway: GatewayId) {
        self.gateways.insert(gateway);
    }

    pub(crate) fn lives(&self, gateway: GatewayId) -> bool {
        self.gateways.contains(&gateway)
    }

    /// The gateway can surely send no more. What it hasn't told is lost.
    pub(crate) fn ended(&mut self, gateway: GatewayId) {
        self.gateways.remove(&gateway);
        self.calls.retain(|_, claim| {
            claim.gateway != gateway || matches!(claim.state, State::Settled(_))
        });
    }

    /// Whether a gateway of this machine has ended, with nothing left to tell.
    pub(crate) fn is_gone(&self, gateway: GatewayId) -> bool {
        let is_its = |claim: &Claim| claim.gateway == gateway;
        NodeId::of(gateway) == self.machine
            && !self.lives(gateway)
            && !self.calls.values().any(is_its)
    }

    /// Does what came of a record that was just applied, if it is about a call of these gateways.
    pub(crate) fn applied(
        &mut self,
        rows: &dyn Rows,
        (news, tasks): (News, &[Task]),
        now: Time,
    ) -> io::Result<Vec<Action>> {
        let mut actions = Vec::new();
        if let News::Settled(attempt) = news
            && self.holds(attempt)
        {
            actions.extend(self.drop_if_closed(rows, attempt)?);
        }
        for task in tasks {
            match *task {
                Task::Send(attempt) => actions.extend(self.send(rows, attempt, now)?),
                Task::Stop(attempt) if self.is_out(attempt) => {
                    actions.push(Action::Stop(attempt));
                }
                Task::Stop(_) | Task::Step(_) | Task::Claim(_) | Task::Wake(..) => {}
            }
        }
        Ok(actions)
    }

    /// Forgets a call once the log has what became of it, which a person may have said.
    fn drop_if_closed(&mut self, rows: &dyn Rows, attempt: Attempt) -> io::Result<Option<Action>> {
        if rows::claimed_by(rows, attempt)?.is_some() {
            return Ok(None);
        }
        let is_out = self.is_out(attempt);
        self.calls.remove(&attempt);
        Ok(is_out.then_some(Action::Stop(attempt)))
    }

    fn send(&mut self, rows: &dyn Rows, attempt: Attempt, now: Time) -> io::Result<Option<Action>> {
        let gateway = rows::claimed_by(rows, attempt)?;
        let Some(gateway) = gateway.filter(|gateway| self.lives(*gateway)) else {
            return Ok(None);
        };
        let errand = rows::errand(rows, attempt, Some(gateway))?;
        // A machine that was cut off may learn of its own claim long after.
        let is_late = errand.deadline <= now;
        let state = if is_late {
            State::Settled(NEVER_LEFT)
        } else {
            State::Out
        };
        self.calls.insert(attempt, Claim { gateway, state });
        Ok((!is_late).then_some(Action::Call(errand)))
    }

    /// Takes in the rows of a copy. The records it covers were never applied here, so claims among
    /// them are new to this machine.
    pub(crate) fn skipped(&mut self, rows: &dyn Rows, now: Time) -> io::Result<Vec<Action>> {
        let mut actions = Vec::new();
        for attempt in self.calls.keys().copied().collect::<Vec<_>>() {
            actions.extend(self.drop_if_closed(rows, attempt)?);
        }
        for task in tasks(rows) {
            match task? {
                Task::Send(attempt) if !self.holds(attempt) => {
                    actions.extend(self.send(rows, attempt, now)?);
                }
                Task::Stop(attempt) => actions.extend(self.skip_stopped(rows, attempt)?),
                Task::Step(_) | Task::Claim(_) | Task::Send(_) => {}
                Task::Wake(..) => break,
            }
        }
        Ok(actions)
    }

    fn skip_stopped(&mut self, rows: &dyn Rows, attempt: Attempt) -> io::Result<Option<Action>> {
        if self.holds(attempt) {
            return Ok(self.is_out(attempt).then_some(Action::Stop(attempt)));
        }
        if let Some(gateway) = rows::claimed_by(rows, attempt)?
            && self.lives(gateway)
        {
            let state = State::Settled(NEVER_LEFT);
            self.calls.insert(attempt, Claim { gateway, state });
        }
        Ok(None)
    }

    pub(crate) fn holds(&self, attempt: Attempt) -> bool {
        self.calls.contains_key(&attempt)
    }

    fn is_out(&self, attempt: Attempt) -> bool {
        let claim = self.calls.get(&attempt);
        claim.is_some_and(|claim| matches!(claim.state, State::Out))
    }

    /// Keeps what became of one of these attempts until the log has it. The first word counts.
    pub(crate) fn settled(&mut self, attempt: Attempt, evidence: Evidence) {
        if let Some(claim) = self.calls.get_mut(&attempt)
            && matches!(claim.state, State::Out)
        {
            claim.state = State::Settled(evidence);
        }
    }

    /// All that the log still lacks, to be said again.
    pub(crate) fn evidence(&self) -> impl Iterator<Item = (Attempt, Evidence)> {
        self.calls
            .iter()
            .filter_map(|(attempt, claim)| match &claim.state {
                State::Settled(evidence) => Some((*attempt, evidence.clone())),
                State::Out => None,
            })
    }
}
