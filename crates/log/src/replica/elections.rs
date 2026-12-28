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

    /// Only follows from now on, for a node that may have forgotten what it promised. `term` is the
    /// highest of the others, and its vote in that counts as given. `through` are the term and index
    /// of the furthest entry that any of them had. In later terms it votes for whoever has as much.
    pub fn only_follow(&mut self, term: u64, through: (u64, u64)) {
        self.only_follows = Some(through);
        let raft = &mut self.node.raft;
        if term >= raft.term {
            raft.become_follower(term, raft::INVALID_ID);
            raft.vote = raft.id;
        }
    }

    /// The node has again whatever it promised.
    pub fn take_part(&mut self) {
        self.only_follows = None;
    }

    /// Whether this node may take such a message. While it only follows, it calls no election, and
    /// whoever wants its vote needs all that it may have promised to keep. raft-rs then compares the
    /// candidate with what the node has by now.
    pub(super) fn may_hear(&self, message: &Message) -> bool {
        let Some(through) = self.only_follows else {
            return true;
        };
        match message.msg_type() {
            MessageType::MsgTimeoutNow => false,
            MessageType::MsgRequestVote | MessageType::MsgRequestPreVote => {
                (message.log_term, message.index) >= through
            }
            _ => true,
        }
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
        if self.restoring || self.only_follows.is_some() {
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
        if self.only_follows.is_some() {
            return self.tick_as_follower();
        }
        self.draw_timeout();
        self.node.tick();
        self.draw_timeout();
        self.try_hand_over();
    }

    /// Lets the time go on in which raft-rs believes in a silent leader, and so ignores whoever wants
    /// to be the next. It stops before raft-rs would call an election.
    fn tick_as_follower(&mut self) {
        let raft = &mut self.node.raft;
        raft.set_randomized_election_timeout(2 * ELECTION_TICKS - 1);
        self.drawn = None;
        if raft.election_elapsed < ELECTION_TICKS {
            self.node.tick();
        }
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
    use raft::eraftpb::Entry;

    use super::*;
    use crate::journal::Saved;

    /// The fifth term is the highest that the node was told, and this the furthest entry.
    const THROUGH: (u64, u64) = (5, 2);

    fn follower() -> Replica {
        let mut node = Replica::new(Saved::default(), 2, &[1, 2, 3], 0).unwrap();
        node.only_follow(5, THROUGH);
        node
    }

    fn message(kind: MessageType, term: u64, (log_term, index): (u64, u64)) -> Message {
        let mut message = Message::default();
        message.set_msg_type(kind);
        (message.from, message.to, message.term) = (1, 2, term);
        (message.log_term, message.index) = (log_term, index);
        message
    }

    /// What the node answers once its disk has all.
    fn answers(node: &mut Replica, message: Message) -> Vec<Message> {
        node.receive(message).unwrap();
        node.advance();
        while node.queued_for_disk() {
            node.take_writes();
            node.persisted();
            node.advance();
        }
        node.take_messages(true)
    }

    /// Whether the node votes for the one that asks in this term and has so much. If it does, it has
    /// to have said so before the election, too.
    fn votes(node: &mut Replica, term: u64, end: (u64, u64)) -> bool {
        let [early, vote] =
            [MessageType::MsgRequestPreVote, MessageType::MsgRequestVote].map(|it| {
                let answers = answers(node, message(it, term, end));
                answers.iter().any(|answer| !answer.reject)
            });
        assert_eq!(early, vote, "term {term}, {end:?}");
        vote
    }

    #[test]
    fn a_node_that_forgot_votes_only_for_those_who_have_what_it_may_have_promised() {
        let mut node = follower();
        assert!(!votes(&mut node, 6, (5, 1)));
        assert!(!votes(&mut node, 6, (4, 9)));
        assert_eq!(node.term(), 5);
        assert!(votes(&mut node, 6, THROUGH));
        assert!(votes(&mut follower(), 6, (6, 1)));
    }

    #[test]
    fn a_node_that_forgot_does_not_vote_again_in_a_term_of_before() {
        let mut node = follower();
        for term in [4, 5] {
            let vote = message(MessageType::MsgRequestVote, term, THROUGH);
            assert!(answers(&mut node, vote).iter().all(|answer| answer.reject));
        }
        node.take_part();
        let vote = message(MessageType::MsgRequestVote, 5, THROUGH);
        assert!(answers(&mut node, vote).iter().all(|answer| answer.reject));
        assert!(votes(&mut node, 6, (0, 0)));
    }

    /// The leader of the fifth term sends so many entries.
    fn append(count: u64) -> Message {
        let mut append = message(MessageType::MsgAppend, 5, (0, 0));
        let entries = (1..=count).map(|index| Entry {
            term: 5,
            index,
            ..Entry::default()
        });
        append.entries = entries.collect();
        append
    }

    #[test]
    fn what_a_node_confirmed_since_it_forgot_counts_as_well() {
        let mut node = follower();
        answers(&mut node, append(4));
        for _ in 0..ELECTION_TICKS {
            node.tick();
        }
        assert!(!votes(&mut node, 6, (5, 3)));
        assert!(votes(&mut node, 6, (5, 4)));
    }

    #[test]
    fn a_node_that_forgot_votes_once_its_leader_is_silent_and_never_leads() {
        let mut node = follower();
        answers(&mut node, append(1));
        node.tick();
        assert!(!votes(&mut node, 6, THROUGH), "its leader is there");
        for _ in 0..100 {
            node.tick();
        }
        node.campaign().unwrap();
        answers(&mut node, message(MessageType::MsgTimeoutNow, 5, (0, 0)));
        assert_eq!(node.term(), 5, "it called an election");
        assert!(votes(&mut node, 6, THROUGH));
    }
}
