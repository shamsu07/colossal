//! One node's copy of the replicated journal, kept the same as the others' by raft-rs, the Raft
//! library TiKV runs on.
//!
//! raft-rs does no I/O of its own. After each change it hands back what is ready: entries and hard
//! state to save, messages to send, and entries that are now committed. A replica saves them in its
//! journal and puts the messages in its outbox for the caller to deliver. Any message may be lost,
//! delayed, repeated or reordered.
//!
//! As the design asks (L3-D1), nodes never start an election on their own: the controller decides
//! when a node campaigns. Only the leader's clock runs, and each tick sends a heartbeat, which also
//! brings back followers that missed messages.

use std::mem;
use std::path::Path;

use raft::eraftpb::{Entry, Message};
use raft::storage::MemStorage;
use raft::{Config, GetEntriesContext, RawNode, StateRole, Storage};
use slog::{Discard, Logger, o};
use wasmtime::{Result, bail};

use crate::journal::Journal;

pub struct Replica {
    node: RawNode<MemStorage>,
    journal: Journal,
    outbox: Vec<Message>,
}

impl Replica {
    /// Opens node `id` of the group `members`, with its journal at `path`.
    pub fn open(id: u64, members: &[u64], path: &Path) -> Result<Self> {
        if !members.contains(&id) {
            bail!("node {id} is not one of the members {members:?}");
        }
        let (journal, entries, state) = Journal::open(path)?;
        let storage = MemStorage::new_with_conf_state((members.to_vec(), Vec::new()));
        storage.wl().append(&entries)?;
        storage.wl().set_hardstate(state);
        let config = Config {
            id,
            heartbeat_tick: 1,
            // A follower that is behind catches up a megabyte of entries per message.
            max_size_per_msg: 1 << 20,
            ..Config::default()
        };
        let node = RawNode::new(&config, storage, &Logger::root(Discard, o!()))?;
        Ok(Self {
            node,
            journal,
            outbox: Vec::new(),
        })
    }

    pub fn is_leader(&self) -> bool {
        self.node.raft.state == StateRole::Leader
    }

    /// Whether this node leads and has committed an entry of its own term. Then every entry before
    /// it is committed too, so the log holds everything any earlier leader committed. A new
    /// leader must not serve before that (review 2.2).
    pub fn serving(&self) -> bool {
        self.is_leader() && self.node.raft.commit_to_current_term()
    }

    /// The index of the last committed entry.
    pub fn commit(&self) -> u64 {
        self.node.raft.raft_log.committed
    }

    pub fn campaign(&mut self) -> Result<()> {
        Ok(self.node.campaign()?)
    }

    /// Advances the leader's clock by one tick, which sends a heartbeat. Other nodes' clocks stand
    /// still, so they never start an election.
    pub fn tick(&mut self) {
        if self.is_leader() {
            self.node.tick();
        }
    }

    /// Proposes an entry of `records` and returns its index.
    pub fn propose(&mut self, records: Vec<u8>) -> Result<u64> {
        self.node.propose(Vec::new(), records)?;
        Ok(self.node.raft.raft_log.last_index())
    }

    pub fn receive(&mut self, message: Message) -> Result<()> {
        Ok(self.node.step(message)?)
    }

    /// Takes the messages to send. Each names its receiver.
    pub fn outbox(&mut self) -> Vec<Message> {
        mem::take(&mut self.outbox)
    }

    /// Saves what raft-rs has ready and queues its messages, as the raft-rs documentation
    /// prescribes. Returns the entries that are newly committed, oldest first.
    pub fn advance(&mut self) -> Result<Vec<Entry>> {
        let mut committed = Vec::new();
        while self.node.has_ready() {
            let mut ready = self.node.ready();
            // Nothing compacts the log yet, so no leader ever sends a snapshot.
            if !ready.snapshot().is_empty() {
                bail!("snapshots are not supported yet");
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

    /// Every committed entry, oldest first.
    pub fn committed(&self) -> Result<Vec<Entry>> {
        let context = GetEntriesContext::empty(false);
        Ok(self
            .node
            .store()
            .entries(1, self.commit() + 1, None, context)?)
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
        let open = |id: u64| Replica::open(id, &MEMBERS, &dir.path().join(id.to_string())).unwrap();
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

    /// Saves what every node has ready, and puts its messages on the network.
    fn advance(nodes: &mut BTreeMap<u64, Replica>, network: &mut Vec<Message>) {
        for node in nodes.values_mut() {
            node.advance().unwrap();
            network.extend(node.outbox());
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

    /// Checks Raft's safety rules: one leader per term, every node agrees on what any node knows
    /// to be committed, and a majority holds every committed entry.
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
            let known = &log[..usize::try_from(node.commit()).unwrap()];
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
