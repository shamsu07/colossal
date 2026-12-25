//! Who leads a group, and handing the lead over.
//!
//! Groups elect their own leaders, as etcd and TiKV run Raft. Pre-vote keeps a node that can't win
//! from disrupting a leader, and check-quorum makes a leader cut off from its majority step down.
//! Elections time out after 10 to 20 ticks, ten times the heartbeat, as etcd suggests.
//!
//! raft-rs draws each election timeout from the thread's random generator, which nothing can seed.
//! The replica draws them again from a stream per node and partition, so that a simulated run is
//! the same every time its seed runs, without aligning all the groups' elections.

use raft::eraftpb::{Message, MessageType};
use raft::{StateRole, Storage as _};
use rand_chacha::rand_core::Rng as _;

use super::Replica;
use crate::Result;

pub(super) const ELECTION_TICKS: usize = 10;

/// The peer that is to lead, if it has the entries through `index` before `ticks` run out.
pub(super) struct Successor {
    id: u64,
    index: u64,
    ticks: usize,
}

impl Replica {
    pub fn leader(&self) -> Option<u64> {
        let leader = self.node.raft.leader_id;
        (leader != raft::INVALID_ID).then_some(leader)
    }

    pub fn term(&self) -> u64 {
        self.node.raft.term
    }

    pub fn is_leader(&self) -> bool {
        self.node.raft.state == StateRole::Leader
    }

    /// Leads, and has committed an entry of its own term, so its log holds everything earlier
    /// leaders committed.
    pub fn can_serve(&self) -> bool {
        // Two peers can form a quorum before the new leader's disk finishes.
        // Do not resume agents until the current term is applied here too.
        self.is_leader()
            && self.node.raft.commit_to_current_term()
            && self.node.store().term(self.applied()) == Ok(self.term())
    }

    /// Starts an election at once, skipping pre-vote and the followers' leases as a leadership
    /// transfer does, for a caller that chooses the leader. A candidate ignores it, as does a
    /// replica restoring a snapshot.
    pub fn campaign(&mut self) -> Result<()> {
        if self.restoring {
            return Ok(());
        }
        let id = self.node.raft.id;
        let mut timeout = Message::default();
        timeout.set_msg_type(MessageType::MsgTimeoutNow);
        timeout.from = id;
        timeout.to = id;
        Ok(self.node.step(timeout)?)
    }

    /// Has a leader hand its lead to `peer` by leader transfer, once `peer` answers and has
    /// all that the log holds now. A transfer holds up proposals until `peer` has the rest too, and
    /// raft-rs gives up on it after an election timeout. So a `peer` that takes longer than that to
    /// catch up is left alone.
    pub fn hand_over(&mut self, peer: u64) {
        self.successor = Some(Successor {
            id: peer,
            index: self.node.raft.raft_log.last_index(),
            ticks: ELECTION_TICKS,
        });
    }

    /// Whether raft-rs drops proposals because the lead is on its way to a peer.
    pub fn is_handing_over(&self) -> bool {
        self.node.raft.lead_transferee.is_some()
    }

    fn try_hand_over(&mut self) {
        let Some(mut successor) = self.successor.take() else {
            return;
        };
        let peer = self.node.raft.prs().get(successor.id);
        // Check-quorum clears `recent_active` every election timeout, so one look isn't enough.
        let is_ready =
            peer.is_some_and(|peer| peer.recent_active && peer.matched >= successor.index);
        if self.is_leader() && is_ready {
            self.node.transfer_leader(successor.id);
        } else if successor.ticks > 0 {
            successor.ticks -= 1;
            self.successor = Some(successor);
        }
    }

    /// Advances the clock, except while restoring a snapshot.
    pub fn tick(&mut self) {
        if self.restoring {
            return;
        }
        self.draw_timeout();
        self.node.tick();
        self.draw_timeout();
        self.try_hand_over();
    }

    fn draw_timeout(&mut self) {
        let raft = &mut self.node.raft;
        let role = Some((raft.term, raft.state));
        if self.drawn != role {
            self.drawn = role;
            let draw = usize::try_from(self.random.next_u32()).expect("a u32 fits in a usize");
            raft.set_randomized_election_timeout(ELECTION_TICKS + draw % ELECTION_TICKS);
        }
    }
}
