//! Starting gateways for owners who have none, and ending idle ones that take up their places.

use std::collections::BTreeSet;
use std::io;
use std::time::{Duration, Instant};

use colossal_core::{BoundaryId, GatewayId};
use colossal_node::Node;

use super::places::Full;
use super::{Calls, Sent, is_over};

/// How many owners get a gateway at once, or are found to have to wait. To start one takes a while, in
/// which nothing else goes on.
const LOOKS: usize = 20;
/// How long to wait before another gateway is started if one couldn't.
const AGAIN: Duration = Duration::from_secs(1);

enum Look {
    Changed,
    /// Nothing can be done for the owner now.
    Stuck,
}

impl Calls {
    /// Starts gateways for those whose turn it is, as far as there are places. Tells whether there may
    /// be more to do now.
    pub(super) fn start_gateways(&mut self, node: &mut Node) -> io::Result<bool> {
        let mut has_changed = false;
        // If one of them comes again, it is enough for now. The others are next the next time.
        let mut stuck = BTreeSet::new();
        for _ in 0..LOOKS {
            if !node.may_begin() || Instant::now() < self.next_start {
                break;
            }
            let Some(owner) = self.places.next() else {
                break;
            };
            match self.look(node, owner)? {
                Look::Changed => {
                    has_changed = true;
                    stuck.clear();
                }
                Look::Stuck if stuck.insert(owner) => {}
                Look::Stuck => break,
            }
        }
        Ok(has_changed)
    }

    /// Gives this owner a gateway if there is a place, or ends an idle one if that makes a place.
    fn look(&mut self, node: &mut Node, owner: BoundaryId) -> io::Result<Look> {
        let is_over = |need| is_over(&self.sent, node.rows(), need);
        let firsts = self.lines.firsts(owner, is_over)?;
        if firsts.is_empty() {
            self.places.forget(owner);
            self.lines.go_on(owner);
            return Ok(Look::Changed);
        }
        if !firsts.iter().any(|need| self.may_begin(node, *need)) {
            self.places.pass(owner);
            return Ok(Look::Stuck);
        }
        if let Some(full) = self.places.full(owner) {
            let Some(gateway) = self.spare(full) else {
                self.places.stay(owner);
                return Ok(Look::Stuck);
            };
            self.pool.end(gateway);
            self.places.inherit(owner, gateway);
            return Ok(Look::Changed);
        }
        let Some(gateway) = self.start(node, owner) else {
            self.places.stay(owner);
            return Ok(Look::Stuck);
        };
        self.places.take(owner, gateway);
        self.lines.go_on(owner);
        Ok(Look::Changed)
    }

    /// The longest unused gateway that can end to make a place. One that the log names for a call, or
    /// is about to, isn't idle: nobody else may send that call.
    fn spare(&self, full: Full) -> Option<GatewayId> {
        let mut idle = self.pool.idle();
        idle.retain(|gateway| self.places.is_of(*gateway, full));
        if idle.is_empty() {
            // There may be very many calls to look through.
            return None;
        }
        let sent = self.sent.values().filter_map(|sent| match sent {
            Sent::Waiting { gateway, .. } => *gateway,
            Sent::Out { .. } => None,
        });
        let named: BTreeSet<_> = sent.chain(self.claims.gateways()).collect();
        idle.into_iter().find(|gateway| !named.contains(gateway))
    }

    /// None if no gateway starts now.
    fn start(&mut self, node: &mut Node, owner: BoundaryId) -> Option<GatewayId> {
        let gateway = self.pool.start(owner, || node.name_gateway());
        let trouble = gateway.as_ref().err().map(ToString::to_string);
        if let Some(trouble) = &trouble {
            self.next_start = Instant::now() + AGAIN;
            if self.trouble.as_ref() != Some(trouble) {
                eprintln!("no gateway starts: {trouble}");
            }
        }
        self.trouble = trouble;
        gateway.ok()
    }
}
