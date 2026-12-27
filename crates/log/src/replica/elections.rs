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
use raft::{Progress, StateRole, Storage as _};
use rand_chacha::rand_core::Rng as _;

use super::{Replica, WINDOW};
use crate::Result;

pub(super) const ELECTION_TICKS: usize = 10;

/// The peer that is to lead, if it has the entries through `index` before `ticks` run out.
pub(super) struct Successor {
    id: u64,
    index: u64,
    ticks: usize,
}

/// Whether it asks for a vote, or for a candidate.
pub(super) fn is_election(message: &Message) -> bool {
    matches!(
        message.msg_type(),
        MessageType::MsgRequestVote | MessageType::MsgRequestPreVote | MessageType::MsgTimeoutNow
    )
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

    /// Takes no part in elections from now on, for a node that may have forgotten what it promised in
    /// `term`, the highest of the others. Its vote in that term counts as given.
    pub fn abstain(&mut self, term: u64) {
        self.abstains = true;
        let raft = &mut self.node.raft;
        if term >= raft.term {
            raft.become_follower(term, raft::INVALID_ID);
            raft.vote = raft.id;
        }
    }

    /// The node knows again whatever it promised.
    pub fn stop_abstaining(&mut self) {
        self.abstains = false;
    }

    /// The peer may have lost what it said it has. Without this a leader would never send it again.
    pub fn begin_anew(&mut self, peer: u64) {
        let next = self.last().1 + 1;
        if self.is_leader()
            && let Some(progress) = self.node.raft.mut_prs().get_mut(peer)
        {
            *progress = Progress::new(next, WINDOW);
            self.recovering.remove(&peer);
        }
    }

    /// The term and index of the last entry, which may not be durable yet.
    pub fn last(&self) -> (u64, u64) {
        let log = &self.node.raft.raft_log;
        (log.last_term(), log.last_index())
    }

    /// The term and index of the [last entry applied](Self::applied). None while a snapshot is about to
    /// take its place.
    pub fn last_applied(&self) -> Option<(u64, u64)> {
        let index = self.applied();
        let term = self.node.store().term(index).ok()?;
        Some((term, index))
    }

    /// Starts an election at once, skipping pre-vote and the followers' leases as a leadership
    /// transfer does, for a caller that chooses the leader. A candidate ignores it, as does a
    /// replica restoring a snapshot.
    pub fn campaign(&mut self) -> Result<()> {
        if self.restoring || self.abstains {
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

    /// Advances the clock, except while restoring a snapshot. A node that abstains needs none, since
    /// a follower's clock only says when to call an election.
    pub fn tick(&mut self) {
        if self.restoring || self.abstains {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Saved;

    fn asks_for_a_vote(term: u64) -> Message {
        let mut message = Message::default();
        message.set_msg_type(MessageType::MsgRequestVote);
        (message.from, message.to, message.term) = (1, 2, term);
        message
    }

    /// Whether the node votes for the one that asks in this term. It has lost its leader.
    fn votes(node: &mut Replica, term: u64) -> bool {
        node.receive(asks_for_a_vote(term)).unwrap();
        node.advance();
        while node.queued_for_disk() {
            node.take_writes();
            node.persisted();
        }
        let answers = node.take_messages(true);
        answers.iter().any(|answer| !answer.reject)
    }

    #[test]
    fn a_node_that_may_have_voted_already_does_not_vote_again() {
        let mut node = Replica::new(Saved::default(), 2, &[1, 2, 3], 0).unwrap();
        node.abstain(5);
        assert!(!votes(&mut node, 6), "it still abstains");
        assert_eq!(node.term(), 5);
        for _ in 0..100 {
            node.tick();
        }
        node.campaign().unwrap();
        assert_eq!(node.term(), 5, "it called an election");

        node.stop_abstaining();
        assert!(!votes(&mut node, 5));
        assert!(votes(&mut node, 6));
    }
}
