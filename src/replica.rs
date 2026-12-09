//! One node's replica of the journal, driven by raft-rs.
//!
//! raft-rs does no I/O: the replica persists what it has ready to the journal and queues its
//! messages for the caller to deliver, which may lose, repeat or reorder them.
//!
//! Groups elect their own leaders, as etcd and TiKV run Raft (L3-D1). Pre-vote keeps a node that
//! can't win from disrupting a leader, and check-quorum makes a leader cut off from its majority
//! step down. Elections time out after 10 to 20 ticks, ten times the heartbeat, as etcd suggests.
//!
//! raft-rs draws each election timeout from the thread's random generator, which nothing can seed.
//! The replica draws them again from a generator seeded with its node's id, so that a simulated
//! run is the same every time its seed runs.

use std::mem;
use std::path::Path;

use raft::eraftpb::{Entry, Message, MessageType};
use raft::storage::MemStorage;
use raft::{Config, GetEntriesContext, RawNode, StateRole, Storage};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use slog::{Discard, Logger, o};

use crate::journal::Journal;
use crate::{Error, Result};

const ELECTION_TICKS: usize = 10;

pub(crate) struct Replica {
    node: RawNode<MemStorage>,
    journal: Journal,
    outbox: Vec<Message>,
    random: ChaCha20Rng,
    /// raft-rs draws a new timeout whenever its term or role changes, so the replica does too.
    drawn: Option<(u64, StateRole)>,
}

impl Replica {
    pub(crate) fn open(path: &Path, id: u64, members: &[u64]) -> Result<Self> {
        if !members.contains(&id) {
            return Err(Error::NotMember(id));
        }
        let (journal, entries, state) = Journal::open(path)?;
        let storage = MemStorage::new_with_conf_state((members.to_vec(), Vec::new()));
        storage.wl().append(&entries)?;
        storage.wl().set_hardstate(state);
        let config = Config {
            id,
            election_tick: ELECTION_TICKS,
            heartbeat_tick: 1,
            pre_vote: true,
            check_quorum: true,
            max_size_per_msg: 1 << 20,
            ..Config::default()
        };
        let node = RawNode::new(&config, storage, &Logger::root(Discard, o!()))?;
        Ok(Self {
            node,
            journal,
            outbox: Vec::new(),
            random: ChaCha20Rng::seed_from_u64(id),
            drawn: None,
        })
    }

    pub(crate) fn leader(&self) -> Option<u64> {
        let leader = self.node.raft.leader_id;
        (leader != raft::INVALID_ID).then_some(leader)
    }

    pub(crate) fn term(&self) -> u64 {
        self.node.raft.term
    }

    pub(crate) fn is_leader(&self) -> bool {
        self.node.raft.state == StateRole::Leader
    }

    /// Leads, and has committed an entry of its own term, so its log holds everything earlier
    /// leaders committed (review 2.2).
    pub(crate) fn can_serve(&self) -> bool {
        self.is_leader() && self.node.raft.commit_to_current_term()
    }

    pub(crate) fn commit_index(&self) -> u64 {
        self.node.raft.raft_log.committed
    }

    /// Starts an election at once, skipping pre-vote and the followers' leases as a leadership
    /// transfer does: how the controller designates a leader (L3-D1). A candidate ignores it.
    pub(crate) fn campaign(&mut self) -> Result<()> {
        let id = self.node.raft.id;
        let mut timeout = Message::default();
        timeout.set_msg_type(MessageType::MsgTimeoutNow);
        timeout.from = id;
        timeout.to = id;
        Ok(self.node.step(timeout)?)
    }

    pub(crate) fn tick(&mut self) {
        self.draw_timeout();
        self.node.tick();
        self.draw_timeout();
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

    /// Returns the new entry's index.
    pub(crate) fn propose(&mut self, records: Vec<u8>) -> Result<u64> {
        self.node.propose(Vec::new(), records)?;
        Ok(self.node.raft.raft_log.last_index())
    }

    pub(crate) fn receive(&mut self, message: Message) -> Result<()> {
        Ok(self.node.step(message)?)
    }

    pub(crate) fn take_messages(&mut self) -> Vec<Message> {
        mem::take(&mut self.outbox)
    }

    /// Runs raft-rs's ready loop and returns the newly committed entries, oldest first.
    pub(crate) fn advance(&mut self) -> Result<Vec<Entry>> {
        let mut committed = Vec::new();
        while self.node.has_ready() {
            let mut ready = self.node.ready();
            // Nothing compacts the log yet, so no leader should send one.
            if !ready.snapshot().is_empty() {
                return Err(Error::Unsupported("snapshots"));
            }
            self.outbox.extend(ready.take_messages());
            committed.extend(ready.take_committed_entries());
            self.journal.append(ready.entries())?;
            self.node.mut_store().wl().append(ready.entries())?;
            if let Some(state) = ready.hs() {
                self.journal.save_state(state)?;
                self.node.mut_store().wl().set_hardstate(state.clone());
            }
            self.outbox.extend(ready.take_persisted_messages());
            let mut light = self.node.advance(ready);
            if let Some(commit) = light.commit_index() {
                self.node.mut_store().wl().mut_hard_state().commit = commit;
            }
            self.outbox.extend(light.take_messages());
            committed.extend(light.take_committed_entries());
            self.node.advance_apply();
        }
        Ok(committed)
    }

    pub(crate) fn committed_entries(&self) -> Result<Vec<Entry>> {
        let context = GetEntriesContext::empty(false);
        Ok(self
            .node
            .store()
            .entries(1, self.commit_index() + 1, None, context)?)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use rand_chacha::ChaCha20Rng;
    use rand_chacha::rand_core::{Rng, SeedableRng};

    use super::*;

    const MEMBERS: [u64; 3] = [1, 2, 3];

    #[test]
    fn random_faults_never_change_a_committed_entry() {
        let dir = tempfile::tempdir().unwrap();
        let open = |id: u64| Replica::open(&dir.path().join(id.to_string()), id, &MEMBERS).unwrap();
        let mut nodes: BTreeMap<u64, Replica> = MEMBERS.map(|id| (id, open(id))).into();
        let mut network = Vec::new();
        let mut random = ChaCha20Rng::seed_from_u64(0);
        let mut pick = |n: usize| random.next_u32() as usize % n;
        let mut committed = Vec::new();
        let mut leaders = BTreeMap::new();

        for step in 0..2_000_u32 {
            let id = MEMBERS[pick(3)];
            let node = nodes.get_mut(&id).unwrap();
            match pick(40) {
                0 => node.campaign().unwrap(),
                1 => node.tick(),
                2..=7 if node.is_leader() => {
                    node.propose(step.to_le_bytes().to_vec()).unwrap();
                }
                // The node crashes and restarts from its journal.
                8 => drop(nodes.insert(id, open(id))),
                // Messages arrive in any order. Some are lost, and some arrive twice.
                _ if !network.is_empty() => {
                    let message: Message = network.swap_remove(pick(network.len()));
                    if pick(10) == 0 {
                        network.push(message.clone());
                    }
                    if pick(10) != 0 {
                        nodes
                            .get_mut(&message.to)
                            .unwrap()
                            .receive(message)
                            .unwrap();
                    }
                }
                _ => {}
            }
            advance(&mut nodes, &mut network);
            check(&nodes, &mut committed, &mut leaders);
        }
        assert!(
            committed.len() > 50,
            "only {} entries committed",
            committed.len()
        );

        // Once the faults stop, a leader brings every node up to date.
        while !nodes.values().any(Replica::is_leader) {
            for id in MEMBERS {
                nodes.get_mut(&id).unwrap().campaign().unwrap();
                deliver_all(&mut nodes, &mut network);
            }
        }
        let leader = nodes.values_mut().find(|node| node.is_leader()).unwrap();
        leader.tick();
        leader.propose(b"last".to_vec()).unwrap();
        deliver_all(&mut nodes, &mut network);
        check(&nodes, &mut committed, &mut leaders);
        for node in nodes.values() {
            assert_eq!(node.node.raft.raft_log.all_entries(), committed);
        }
    }

    fn advance(nodes: &mut BTreeMap<u64, Replica>, network: &mut Vec<Message>) {
        for node in nodes.values_mut() {
            node.advance().unwrap();
            network.extend(node.take_messages());
        }
    }

    fn deliver_all(nodes: &mut BTreeMap<u64, Replica>, network: &mut Vec<Message>) {
        advance(nodes, network);
        while let Some(message) = network.pop() {
            nodes
                .get_mut(&message.to)
                .unwrap()
                .receive(message)
                .unwrap();
            advance(nodes, network);
        }
    }

    /// Raft's safety rules: one leader per term, agreement on every committed entry, and a
    /// majority holding each one.
    fn check(
        nodes: &BTreeMap<u64, Replica>,
        committed: &mut Vec<Entry>,
        leaders: &mut BTreeMap<u64, u64>,
    ) {
        for (&id, node) in nodes {
            let raft = &node.node.raft;
            if node.is_leader() {
                let term = raft.term;
                assert_eq!(
                    *leaders.entry(term).or_insert(id),
                    id,
                    "two leaders in {term}"
                );
            }
            let log = raft.raft_log.all_entries();
            let known = &log[..usize::try_from(node.commit_index()).unwrap()];
            let shared = known.len().min(committed.len());
            assert_eq!(known[..shared], committed[..shared], "node {id} disagrees");
            if known.len() > committed.len() {
                *committed = known.to_vec();
            }
        }
        for (i, entry) in committed.iter().enumerate() {
            let holders = nodes
                .values()
                .filter(|node| node.node.raft.raft_log.all_entries().get(i) == Some(entry));
            assert!(holders.count() >= 2, "entry {} is on too few nodes", i + 1);
        }
    }
}
