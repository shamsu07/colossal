//! Raft, which keeps the journal the same on a group of nodes. It follows the Raft paper
//! (<https://raft.github.io/raft.pdf>) with one change the design makes (L3-D1): nodes have no
//! election timers. A controller decides when a node campaigns, so elections happen only when it
//! asks. The vote rule still holds, so every later leader has every committed entry.
//!
//! A node talks to the others only through messages. It puts the ones it sends in its outbox, and
//! the caller delivers them; any message may be lost, delayed, repeated or reordered. A node writes
//! its log, term and vote to disk before it sends a message that depends on them.

use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use wasmtime::{Result, bail};

use crate::journal::{Entry, Journal};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// A candidate asks for a vote in `term`. Its log ends at `last_index`, in `last_term`.
    Vote {
        term: u64,
        last_index: usize,
        last_term: u64,
    },
    /// The answer to a vote request.
    Voted { term: u64, granted: bool },
    /// The leader of `term` sends the entries after `prev_index`, whose entry is of `prev_term`,
    /// and its commit index.
    Append {
        term: u64,
        prev_index: usize,
        prev_term: u64,
        entries: Vec<Entry>,
        commit: usize,
    },
    /// The answer to `Append`. If `ok`, the follower's log now matches the leader's through
    /// `index`. If not, it did not match at `prev_index`, and it ends at `index`.
    Appended { term: u64, ok: bool, index: usize },
}

/// One member of a Raft group.
pub struct Raft {
    id: u64,
    /// Every member's id, this node's included.
    members: Vec<u64>,
    journal: Journal,
    role: Role,
    /// The highest index known to be committed.
    commit: usize,
    outbox: Vec<(u64, Message)>,
}

enum Role {
    Follower,
    Candidate { votes: BTreeSet<u64> },
    Leader { peers: BTreeMap<u64, Progress> },
}

/// What a leader knows of a follower's log.
struct Progress {
    /// The index of the next entry to send it.
    next: usize,
    /// The highest index known to match the leader's log.
    matched: usize,
}

impl Raft {
    pub fn new(id: u64, members: &[u64], journal: Journal) -> Result<Self> {
        if !members.contains(&id) {
            bail!("node {id} is not one of the members {members:?}");
        }
        Ok(Self {
            id,
            members: members.to_vec(),
            journal,
            role: Role::Follower,
            commit: 0,
            outbox: Vec::new(),
        })
    }

    pub fn entries(&self) -> &[Entry] {
        self.journal.entries()
    }

    pub fn commit(&self) -> usize {
        self.commit
    }

    pub fn is_leader(&self) -> bool {
        matches!(self.role, Role::Leader { .. })
    }

    /// Whether this node leads and has committed an entry of its own term. Then every entry before
    /// it is committed too, so the log holds everything any earlier leader committed. A new
    /// leader must not serve before that (review 2.2).
    pub fn serving(&self) -> bool {
        self.is_leader() && self.term_at(self.commit) == self.journal.term()
    }

    /// Takes the messages to send, each with its receiver.
    pub fn outbox(&mut self) -> Vec<(u64, Message)> {
        mem::take(&mut self.outbox)
    }

    /// Starts an election for the next term.
    pub fn campaign(&mut self) -> Result<()> {
        let term = self.journal.term() + 1;
        self.journal.set_term(term, Some(self.id))?;
        self.role = Role::Candidate {
            votes: BTreeSet::from([self.id]),
        };
        let (last_index, last_term) = (self.last_index(), self.term_at(self.last_index()));
        for peer in self.peers() {
            let vote = Message::Vote {
                term,
                last_index,
                last_term,
            };
            self.outbox.push((peer, vote));
        }
        self.count_votes()
    }

    /// Appends an entry of `records` to the log, sends it to the followers, and returns its
    /// index. Only a leader may propose.
    pub fn propose(&mut self, records: Vec<u8>) -> Result<usize> {
        if !self.is_leader() {
            bail!("node {} is not the leader", self.id);
        }
        let term = self.journal.term();
        self.journal.append(vec![Entry { term, records }])?;
        self.broadcast();
        self.advance_commit();
        Ok(self.last_index())
    }

    pub fn receive(&mut self, from: u64, message: Message) -> Result<()> {
        let message_term = match &message {
            Message::Vote { term, .. }
            | Message::Voted { term, .. }
            | Message::Append { term, .. }
            | Message::Appended { term, .. } => *term,
        };
        if message_term > self.journal.term() {
            self.journal.set_term(message_term, None)?;
            self.role = Role::Follower;
        }
        let term = self.journal.term();
        match message {
            Message::Vote {
                last_index,
                last_term,
                ..
            } => {
                let up_to_date =
                    (last_term, last_index) >= (self.term_at(self.last_index()), self.last_index());
                let granted = message_term == term
                    && up_to_date
                    && self.journal.vote().is_none_or(|vote| vote == from);
                if granted {
                    self.journal.set_term(term, Some(from))?;
                }
                self.outbox.push((from, Message::Voted { term, granted }));
            }
            Message::Voted { granted, .. } => {
                if let Role::Candidate { votes } = &mut self.role
                    && message_term == term
                    && granted
                {
                    votes.insert(from);
                    self.count_votes()?;
                }
            }
            Message::Append {
                prev_index,
                prev_term,
                entries,
                commit,
                ..
            } => {
                // Unless the sender's term is over, the sender leads this term.
                let current = message_term == term;
                if current {
                    self.role = Role::Follower;
                }
                let ok = current
                    && prev_index <= self.last_index()
                    && self.term_at(prev_index) == prev_term;
                let index = if ok {
                    let index = prev_index + entries.len();
                    self.accept(prev_index, entries)?;
                    self.commit = self.commit.max(commit.min(index));
                    index
                } else {
                    self.last_index()
                };
                self.outbox
                    .push((from, Message::Appended { term, ok, index }));
            }
            Message::Appended { ok, index, .. } => {
                let Role::Leader { peers } = &mut self.role else {
                    return Ok(());
                };
                let Some(peer) = peers.get_mut(&from).filter(|_| message_term == term) else {
                    return Ok(());
                };
                if ok {
                    peer.matched = peer.matched.max(index);
                    peer.next = peer.matched + 1;
                    self.advance_commit();
                } else {
                    peer.next = peer.next.saturating_sub(1).min(index + 1).max(1);
                    self.send_append(from);
                }
            }
        }
        Ok(())
    }

    fn last_index(&self) -> usize {
        self.journal.entries().len()
    }

    /// The term of the entry at `index`, which must be in the log; 0 before the first entry.
    fn term_at(&self, index: usize) -> u64 {
        index
            .checked_sub(1)
            .map_or(0, |i| self.journal.entries()[i].term)
    }

    fn peers(&self) -> Vec<u64> {
        let id = self.id;
        self.members.iter().copied().filter(|&m| m != id).collect()
    }

    fn count_votes(&mut self) -> Result<()> {
        if let Role::Candidate { votes } = &self.role
            && votes.len() * 2 > self.members.len()
        {
            self.lead()?;
        }
        Ok(())
    }

    /// Takes the lead, and appends an empty entry of the new term: once it commits, so has
    /// everything before it.
    fn lead(&mut self) -> Result<()> {
        let next = self.last_index() + 1;
        let peers = self.peers().into_iter();
        self.role = Role::Leader {
            peers: peers
                .map(|peer| (peer, Progress { next, matched: 0 }))
                .collect(),
        };
        self.propose(Vec::new())?;
        Ok(())
    }

    /// Makes the log match the leader's after `prev_index`: keeps the entries it already has, and
    /// drops its own from the first one that conflicts.
    fn accept(&mut self, prev_index: usize, mut entries: Vec<Entry>) -> Result<()> {
        let held = (prev_index + 1..=self.last_index())
            .zip(&entries)
            .take_while(|(index, entry)| self.term_at(*index) == entry.term)
            .count();
        let entries = entries.split_off(held);
        let keep = prev_index + held;
        if entries.is_empty() {
            return Ok(());
        }
        if keep < self.last_index() {
            if keep < self.commit {
                bail!(
                    "node {}: a leader conflicts with a committed entry",
                    self.id
                );
            }
            self.journal.truncate(keep)?;
        }
        self.journal.append(entries)
    }

    fn broadcast(&mut self) {
        for peer in self.peers() {
            self.send_append(peer);
        }
    }

    /// Sends `peer` every entry it may lack, and the commit index.
    fn send_append(&mut self, peer: u64) {
        let Role::Leader { peers } = &self.role else {
            return;
        };
        let prev_index = peers[&peer].next - 1;
        let append = Message::Append {
            term: self.journal.term(),
            prev_index,
            prev_term: self.term_at(prev_index),
            entries: self.journal.entries()[prev_index..].to_vec(),
            commit: self.commit,
        };
        self.outbox.push((peer, append));
    }

    /// Commits the highest index a majority holds, if its entry is of this term (Raft §5.4.2),
    /// and tells the followers.
    fn advance_commit(&mut self) {
        let Role::Leader { peers } = &self.role else {
            return;
        };
        let mut matched: Vec<usize> = peers.values().map(|peer| peer.matched).collect();
        matched.push(self.last_index());
        matched.sort_unstable();
        // At least a majority holds the entry at this position, and every one after it.
        let held = matched[(matched.len() - 1) / 2];
        if held > self.commit && self.term_at(held) == self.journal.term() {
            self.commit = held;
            self.broadcast();
        }
    }
}

#[cfg(test)]
mod tests {
    use rand_chacha::ChaCha20Rng;
    use rand_chacha::rand_core::{Rng, SeedableRng};

    use super::*;

    const MEMBERS: [u64; 3] = [1, 2, 3];

    /// Messages on their way: sender, receiver, message.
    type Network = Vec<(u64, u64, Message)>;

    #[test]
    fn random_faults_never_change_a_committed_entry() {
        let dir = tempfile::tempdir().unwrap();
        let open = |id: u64| {
            let journal = Journal::open(&dir.path().join(id.to_string())).unwrap();
            Raft::new(id, &MEMBERS, journal).unwrap()
        };
        let mut nodes: BTreeMap<u64, Raft> = MEMBERS.map(|id| (id, open(id))).into();
        let mut network = Network::new();
        let mut random = ChaCha20Rng::seed_from_u64(0);
        let mut pick = |n: usize| random.next_u32() as usize % n;
        let mut committed = Vec::new();
        let mut leaders = BTreeMap::new();

        for step in 0..2_000_u32 {
            let id = MEMBERS[pick(3)];
            match pick(40) {
                0 => nodes.get_mut(&id).unwrap().campaign().unwrap(),
                // The node crashes and restarts from its journal.
                1 => drop(nodes.insert(id, open(id))),
                2..=7 if nodes[&id].is_leader() => {
                    let records = step.to_le_bytes().to_vec();
                    nodes.get_mut(&id).unwrap().propose(records).unwrap();
                }
                // Messages arrive in any order. Some are lost, and some arrive twice.
                _ if !network.is_empty() => {
                    let (from, to, message) = network.swap_remove(pick(network.len()));
                    if pick(10) == 0 {
                        network.push((from, to, message.clone()));
                    }
                    if pick(10) != 0 {
                        nodes.get_mut(&to).unwrap().receive(from, message).unwrap();
                    }
                }
                _ => {}
            }
            send(&mut nodes, &mut network);
            check(&nodes, &mut committed, &mut leaders);
        }
        assert!(
            committed.len() > 50,
            "only {} entries committed",
            committed.len()
        );

        // Once the faults stop, a leader brings every node up to date.
        while !nodes.values().any(Raft::is_leader) {
            for id in MEMBERS {
                nodes.get_mut(&id).unwrap().campaign().unwrap();
                deliver_all(&mut nodes, &mut network);
            }
        }
        let leader = nodes.values_mut().find(|node| node.is_leader()).unwrap();
        leader.propose(b"last".to_vec()).unwrap();
        deliver_all(&mut nodes, &mut network);
        check(&nodes, &mut committed, &mut leaders);
        for node in nodes.values() {
            assert_eq!(node.entries(), committed);
        }
    }

    /// Moves every node's outgoing messages onto the network.
    fn send(nodes: &mut BTreeMap<u64, Raft>, network: &mut Network) {
        for (&from, node) in nodes {
            network.extend(node.outbox().into_iter().map(|(to, m)| (from, to, m)));
        }
    }

    fn deliver_all(nodes: &mut BTreeMap<u64, Raft>, network: &mut Network) {
        send(nodes, network);
        while let Some((from, to, message)) = network.pop() {
            nodes.get_mut(&to).unwrap().receive(from, message).unwrap();
            send(nodes, network);
        }
    }

    /// Checks Raft's safety rules: one leader per term, every node agrees on what any node knows
    /// to be committed, and a majority holds every committed entry.
    fn check(
        nodes: &BTreeMap<u64, Raft>,
        committed: &mut Vec<Entry>,
        leaders: &mut BTreeMap<u64, u64>,
    ) {
        for (&id, node) in nodes {
            if node.is_leader() {
                let term = node.journal.term();
                assert_eq!(
                    *leaders.entry(term).or_insert(id),
                    id,
                    "two leaders in {term}"
                );
            }
            let known = &node.entries()[..node.commit()];
            let shared = known.len().min(committed.len());
            assert_eq!(known[..shared], committed[..shared], "node {id} disagrees");
            if known.len() > committed.len() {
                *committed = known.to_vec();
            }
        }
        for (i, entry) in committed.iter().enumerate() {
            let holders = nodes.values().filter(|n| n.entries().get(i) == Some(entry));
            assert!(holders.count() >= 2, "entry {} is on too few nodes", i + 1);
        }
    }
}
