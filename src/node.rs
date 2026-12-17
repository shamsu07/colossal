//! A node: its replica of every partition, and what it says to other nodes and to clients.
//!
//! `Node` syncs the shared journal. Its caller hands it what arrives, ticks its clock,
//! runs its agents' steps in workers, makes their calls, and delivers what it sends, which may be
//! lost, repeated or reordered. `server` is that caller over TCP, and tests drive it over a
//! simulated network.
//!
//! Each partition's group elects its leader as its clock runs (see `replica`), and Raft's
//! heartbeats repair lost messages. Sending what is unacknowledged again every `RESEND` ticks
//! repairs lost mail.
//!
//! A client hears that its input was taken only once it has committed (see [`Runtime::receipt`]).
//! A state request waits until a quorum confirms the leader and that leader has applied the
//! committed log through the read index. Reads in one batch share a round of heartbeats.
//!
//! The partitions share one journal, so that one sync makes durable what all of them wrote since
//! the last (L2-D2). [`Node::propose`] syncs, once the caller has handed the node what arrived: the
//! more that arrives between syncs, the more each one carries, as in a group commit.

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::path::Path;
use std::{fmt, fs, mem};

use raft::raw_node::is_local_msg;

use crate::agent::{AgentId, Answer, Call, Job, State, Template, TenantId};
use crate::journal::Journal;
use crate::partition::{Mail, Partition};
use crate::runtime::{Receipt, Runtime};
use crate::{Error, Result};

mod auth;
mod buffer;
mod client;
mod server;
mod timing;
mod transfer;
mod wire;
mod writer;

pub use client::Client;
pub use wire::{Reply, Request};

const RESEND: u64 = 10;
/// Maximum pending reads on an isolated partition.
const MAX_READS: usize = 1_024;
/// Reserve enough headroom for a single largest state before reading it.
const MAX_READ_BYTES: usize = 64 << 20;
/// A node hosts all partitions, including their caches and independent queue budgets.
pub(crate) const MAX_DEPTH: u8 = 4;
/// Bound even repeated retries that consume no new event bytes.
const MAX_RECEIPTS: usize = 4_096;

/// A cluster's nodes, and the depth of its partitions. Every node and client of it must agree.
#[derive(Debug, Clone)]
pub struct Cluster {
    pub nodes: BTreeMap<u64, SocketAddr>,
    pub depth: u8,
}

/// One node of a [`Cluster`], holding a replica of every partition.
pub struct Node {
    id: u64,
    cluster: Cluster,
    /// The TCP writer owns the journal while a batch is in flight.
    journal: Option<Box<Journal>>,
    stopped: bool,
    partitions: BTreeMap<Partition, Runtime>,
    next_partition: u64,
    ticks: u64,
    /// Receipt token to connection, agent and pending reply.
    held: BTreeMap<u64, (u64, AgentId, Reply)>,
    timing: Option<Box<timing::Timing>>,
    reads: BTreeMap<Partition, Reads>,
    tokens: u64,
    messages: Vec<(u64, Request)>,
    replies: Vec<(u64, Reply)>,
    read_bytes: usize,
}

#[derive(Default)]
struct Reads {
    queue: VecDeque<Read>,
    /// The last token for which we have sent a quorum request.
    sent: u64,
}

struct Read {
    connection: u64,
    agent: AgentId,
    token: u64,
    term: u64,
}

impl Node {
    /// Opens node `id` of `cluster`, with its journal at `dir/journal` and each partition's store
    /// beside it.
    pub fn open(dir: &Path, id: u64, cluster: Cluster) -> Result<Self> {
        if id == raft::INVALID_ID || !cluster.nodes.contains_key(&id) {
            return Err(Error::NotMember(id));
        }
        if cluster.nodes.contains_key(&raft::INVALID_ID) || cluster.depth > MAX_DEPTH {
            return Err(Error::Refused("invalid cluster configuration".into()));
        }
        fs::create_dir_all(dir)?;
        let members: Vec<u64> = cluster.nodes.keys().copied().collect();
        let (journal, mut saved) =
            Journal::open_node(&dir.join("journal"), id, cluster.depth, &members)?;
        let mut partitions = BTreeMap::new();
        for partition in Partition::all(cluster.depth) {
            let saved = saved.remove(&partition.prefix).unwrap_or_default();
            let store = dir.join(format!("partition-{}.store", partition.prefix));
            let runtime = Runtime::with_log(saved, &store, partition, id, &members, &journal)?;
            partitions.insert(partition, runtime);
        }
        Ok(Self {
            id,
            cluster,
            journal: Some(Box::new(journal)),
            stopped: false,
            partitions,
            next_partition: 0,
            ticks: 0,
            held: BTreeMap::new(),
            timing: None,
            reads: BTreeMap::new(),
            tokens: 0,
            messages: Vec::new(),
            replies: Vec::new(),
            read_bytes: 0,
        })
    }

    /// Adds agent `id` to its partition (see [`Runtime::add`]). Every node must add the same
    /// agents.
    pub fn add(&mut self, id: AgentId, tenant: TenantId, template: &Template) -> Result<()> {
        self.check_running()?;
        self.runtime(id).add(id, tenant, template)
    }

    pub fn tick(&mut self) -> Result<()> {
        self.check_running()?;
        self.stopped = true;
        self.ticks += 1;
        for runtime in self.partitions.values_mut() {
            // A stalled follower must not accumulate elections behind a
            // second unsynced Ready. Leaders still check their quorum.
            if runtime.store().is_none()
                || (self.journal.is_none() && !runtime.is_serving() && runtime.queued_for_disk())
            {
                continue;
            }
            runtime.tick()?;
            if self.ticks.is_multiple_of(RESEND) {
                runtime.resend();
            }
        }
        self.stopped = false;
        Ok(())
    }

    /// Takes `request`, which arrived on `connection`, a number of the caller's that replies to it
    /// go back to.
    pub fn receive(&mut self, connection: u64, request: Request) -> Result<()> {
        self.check_running()?;
        match request {
            Request::Send { .. } | Request::Grant { .. } | Request::GrantOnce { .. }
                if self.held.len() >= MAX_RECEIPTS =>
            {
                self.replies.push((connection, Reply::Busy));
            }
            Request::Raft(partition, message) => {
                let from = message.from;
                let is_peer = message.to == self.id
                    && from != self.id
                    && self.cluster.nodes.contains_key(&from)
                    && !is_local_msg(message.msg_type());
                if is_peer && let Some(runtime) = self.partitions.get_mut(&partition) {
                    self.stopped = true;
                    runtime.receive(*message)?;
                    self.stopped = false;
                }
            }
            Request::Mail(mail) => self.deliver(mail),
            Request::Send {
                request,
                agent,
                event,
            } => {
                let runtime = self.runtime(agent);
                let taken = if runtime.tenant(agent).is_some() {
                    runtime.send_once(request, agent, &event)
                } else {
                    Err(Error::NoAgent(agent))
                };
                self.reply_once_committed(connection, agent, taken.map(|()| Reply::Done));
            }
            Request::Grant { holder, target } => {
                let taken = match (
                    self.runtime(holder).tenant(holder),
                    self.runtime(target).tenant(target),
                ) {
                    (None, _) => Err(Error::NoAgent(holder)),
                    (_, None) => Err(Error::NoAgent(target)),
                    (_, Some(tenant)) => self.runtime(holder).grant(holder, target, tenant),
                };
                self.reply_once_committed(connection, holder, taken.map(Reply::Granted));
            }
            Request::GrantOnce {
                request,
                holder,
                target,
            } => {
                let taken = match self.runtime(target).tenant(target) {
                    Some(tenant) => self
                        .runtime(holder)
                        .grant_once(request, holder, target, tenant),
                    None => Err(Error::NoAgent(target)),
                };
                self.reply_once_committed(connection, holder, taken.map(Reply::Granted));
            }
            Request::State(agent) => {
                let partition = Partition::of(agent, self.cluster.depth);
                let runtime = &self.partitions[&partition];
                let reads = self.reads.entry(partition).or_default();
                if !runtime.is_serving() {
                    self.replies
                        .push((connection, Reply::NotLeader(runtime.leader())));
                } else if reads.queue.len() >= MAX_READS {
                    self.replies.push((connection, Reply::Busy));
                } else {
                    self.tokens += 1;
                    reads.queue.push_back(Read {
                        agent,
                        connection,
                        token: self.tokens,
                        term: runtime.term(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Steps for workers to run, from every partition this node serves (see
    /// [`Runtime::take_jobs`]).
    pub fn take_jobs(&mut self) -> Result<Vec<Job>> {
        self.take_up_to(usize::MAX)
    }

    /// Resume after the last partition served. A busy partition may fill a batch, never all
    /// future batches while another partition has work.
    fn take_up_to(&mut self, limit: usize) -> Result<Vec<Job>> {
        self.check_running()?;
        self.stopped = true;
        let mut jobs = Vec::new();
        let count = self.partitions.len() as u64;
        for _ in 0..count {
            if jobs.len() == limit {
                break;
            }
            let partition = Partition {
                depth: self.cluster.depth,
                prefix: self.next_partition,
            };
            self.next_partition = (self.next_partition + 1) % count;
            let runtime = self
                .partitions
                .get_mut(&partition)
                .expect("a node holds every partition");
            jobs.extend(runtime.take_up_to(limit - jobs.len())?);
        }
        self.stopped = false;
        Ok(jobs)
    }

    /// See [`Runtime::finish`].
    pub fn finish(&mut self, answer: Answer) {
        if !self.stopped {
            self.runtime(answer.agent).finish(answer);
        }
    }

    /// Proposes each partition this node serves (see [`Runtime::propose`]), makes durable what
    /// every partition has journaled since the last time, and returns the calls its agents wait
    /// on. Call it each time the node has been handed what arrived: until then, entries don't
    /// commit, and a follower's messages wait.
    pub fn propose(&mut self) -> Result<Vec<Call>> {
        self.propose_with(|_, _| false)
    }

    fn propose_with(&mut self, replicate: impl FnMut(u64, &Request) -> bool) -> Result<Vec<Call>> {
        self.check_running()?;
        // take_writes drains per-partition queues. Once a shared write fails no replica
        // can safely continue with a partial batch.
        self.stopped = true;
        let mut calls = self.prepare_batch(replicate)?;
        // The embedded API stays synchronous, including follow-up compactions.
        loop {
            let batch = self.take_batch();
            if batch.writes.is_empty() {
                break;
            }
            let journal = self.journal.as_mut().ok_or(Error::Stopped)?;
            let checkpoints = batch.commit(journal, Journal::sync)?;
            calls.extend(self.persisted(checkpoints)?);
        }
        self.stopped = false;
        Ok(calls)
    }

    fn check_running(&self) -> Result<()> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        Ok(())
    }

    /// Seal the offline single-voter rebuild after every group has elected and
    /// committed in its current term. Consume the node so no further work can race.
    pub(crate) fn finish_import(mut self) -> Result<()> {
        self.check_running()?;
        let journal = self.journal.as_mut().ok_or(Error::Stopped)?;
        for (partition, runtime) in &mut self.partitions {
            if let Some(state) = runtime.final_commit()? {
                journal.write(partition.prefix, vec![state])?;
            }
        }
        journal.sync()
    }

    fn prepare_batch(
        &mut self,
        mut replicate: impl FnMut(u64, &Request) -> bool,
    ) -> Result<Vec<Call>> {
        let mut calls = Vec::new();
        for (partition, runtime) in &mut self.partitions {
            if runtime.is_serving() {
                if let Some(reads) = self.reads.get_mut(partition)
                    && let Some(last) = reads.queue.back()
                    && last.term == runtime.term()
                    && last.token > reads.sent
                {
                    runtime.read_index(last.token);
                    reads.sent = last.token;
                }
                calls.extend(runtime.propose()?);
                // Raft lets a serving leader replicate entries while its own disk syncs.
                // Follower replies stay in Replica::held. No receipts, reads or calls
                // leave this node through the early path.
                for message in runtime.take_messages() {
                    let to = message.to;
                    let append = message.msg_type() == raft::eraftpb::MessageType::MsgAppend;
                    let request = Request::Raft(*partition, Box::new(message));
                    if !append || !replicate(to, &request) {
                        self.messages.push((to, request));
                    }
                }
            }
        }
        Ok(calls)
    }

    fn take_batch(&mut self) -> writer::Batch {
        let mut batch = writer::Batch::default();
        for (&partition, runtime) in &mut self.partitions {
            let (writes, checkpoint) = runtime.take_writes();
            if !writes.is_empty() {
                if let Some(checkpoint) = checkpoint {
                    batch.checkpoints.push((partition, checkpoint));
                }
                batch.writes.push((partition.prefix, writes));
            }
        }
        batch
    }

    fn persisted(&mut self, checkpoints: writer::Checkpoints) -> Result<Vec<Call>> {
        for (partition, checkpoint) in checkpoints {
            self.partitions
                .get_mut(&partition)
                .expect("local group")
                .return_store(checkpoint);
        }
        let mut calls = Vec::new();
        for runtime in self.partitions.values_mut() {
            if runtime.submitted() {
                calls.extend(runtime.persisted()?);
            }
        }
        Ok(calls)
    }

    /// Inspect a call that needs reconciliation on the serving replica. This diagnostic is
    /// local. Supply a verified provider result with [`Node::resume`] and propose it.
    pub fn uncertain_call(&mut self, id: AgentId) -> Result<Option<Call>> {
        self.check_running()?;
        self.runtime(id).uncertain_call(id)
    }

    /// Delivers the result of `call`. A late or repeated one is dropped, and if this node has lost
    /// the lead, a new leader can reissue a call unless a pause or result committed.
    pub fn resume(&mut self, call: &Call, result: &[u8]) -> Result<()> {
        self.check_running()?;
        match self.runtime(call.agent).resume(call, result) {
            Ok(()) | Err(Error::NotWaiting { .. } | Error::NotServing) => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Requests for other nodes, by node.
    pub fn take_messages(&mut self) -> Vec<(u64, Request)> {
        if self.stopped {
            return Vec::new();
        }
        self.collect();
        mem::take(&mut self.messages)
    }

    /// Replies for clients, by connection.
    pub fn take_replies(&mut self) -> Vec<(u64, Reply)> {
        if self.stopped {
            return Vec::new();
        }
        self.collect();
        self.read_bytes = 0;
        mem::take(&mut self.replies)
    }

    /// Local committed state, possibly stale. Use [`Request::State`] for a quorum-confirmed read.
    pub fn state(&self, id: AgentId) -> Result<State> {
        self.check_running()?;
        let partition = Partition::of(id, self.cluster.depth);
        self.partitions[&partition].committed_state(id)
    }

    /// The term in which this node serves `partition`'s lead, if it does.
    pub fn serves(&self, partition: Partition) -> Option<u64> {
        self.check_running().ok()?;
        let runtime = self.partitions.get(&partition)?;
        runtime.is_serving().then(|| runtime.term())
    }

    fn runtime(&mut self, agent: AgentId) -> &mut Runtime {
        let partition = Partition::of(agent, self.cluster.depth);
        self.partitions
            .get_mut(&partition)
            .expect("a node holds every partition")
    }

    fn reply_once_committed(&mut self, connection: u64, agent: AgentId, taken: Result<Reply>) {
        match taken {
            Ok(reply) => {
                self.tokens += 1;
                let token = self.tokens;
                if let Some(timing) = &mut self.timing {
                    timing.admit(token);
                }
                self.runtime(agent).receipt(token);
                self.held.insert(token, (connection, agent, reply));
            }
            Err(err) => {
                let reply = self.reply_or_refuse(agent, Err(err));
                self.replies.push((connection, reply));
            }
        }
    }

    fn reply_or_refuse(&mut self, agent: AgentId, answer: Result<Reply>) -> Reply {
        match answer {
            Ok(reply) => reply,
            Err(Error::NotServing) => Reply::NotLeader(self.runtime(agent).leader()),
            Err(Error::Busy) => Reply::Busy,
            Err(err) => Reply::Failed(err.to_string()),
        }
    }

    /// Mail that a partition doesn't take now is sent again later.
    fn deliver(&mut self, mail: Mail) {
        if let Some(runtime) = self.partitions.get_mut(&mail.to()) {
            let _ = runtime.deliver(mail);
        }
    }

    /// A fresh send can share a sync with a fast step on the same agent.
    /// The agent may still be processing an older event in its inbox.
    fn lone_input_since(&self, previous: u64) -> Option<AgentId> {
        if self.held.len() == 1
            && let Some((&token, (_, agent, Reply::Done))) = self.held.first_key_value()
            && token > previous
        {
            return Some(*agent);
        }
        None
    }

    /// Only receipts released by an applied commit or by loss of leadership.
    /// Requests held for a future commit stay in their runtime.
    fn collect_receipts(&mut self) {
        if self.held.is_empty() {
            return;
        }
        for receipt in self
            .partitions
            .values_mut()
            .flat_map(Runtime::take_receipts)
        {
            let (token, committed) = match receipt {
                Receipt::Committed(token) => (token, true),
                Receipt::Unknown(token) => (token, false),
            };
            if let Some((connection, _, reply)) = self.held.remove(&token) {
                if let Some(timing) = &mut self.timing {
                    timing.release(token, committed);
                }
                let reply = if committed { reply } else { Reply::Unknown };
                self.replies.push((connection, reply));
            }
        }
    }

    /// Gathers what the partitions have produced: Raft messages, mail for each partition's leader,
    /// and replies whose input has committed.
    fn collect(&mut self) {
        let mut mail = Vec::new();
        for (&partition, runtime) in &mut self.partitions {
            for message in runtime.take_messages() {
                let to = message.to;
                self.messages
                    .push((to, Request::Raft(partition, Box::new(message))));
            }
            mail.extend(runtime.take_mail());
        }
        for (partition, reads) in &mut self.reads {
            let runtime = &self.partitions[partition];
            if runtime.store().is_none() {
                continue;
            }
            while let Some(read) = reads.queue.front() {
                let reply = if !runtime.is_serving() || runtime.term() != read.term {
                    Reply::NotLeader(runtime.leader())
                } else if read.token <= runtime.confirmed_read() {
                    if self.read_bytes > MAX_READ_BYTES - crate::agent::MAX_STATE {
                        Reply::Busy
                    } else {
                        match runtime.committed_state(read.agent) {
                            Ok(state) => {
                                self.read_bytes += state
                                    .iter()
                                    .map(|(k, v)| 64 + k.len() + v.len())
                                    .sum::<usize>();
                                Reply::State(state)
                            }
                            Err(err) => Reply::Failed(err.to_string()),
                        }
                    }
                } else {
                    break;
                };
                self.replies.push((read.connection, reply));
                reads.queue.pop_front();
            }
        }
        self.collect_receipts();
        for mail in mail {
            match self.partitions.get(&mail.to()).and_then(Runtime::leader) {
                Some(leader) if leader == self.id => self.deliver(mail),
                Some(leader) => self.messages.push((leader, Request::Mail(mail))),
                None => {}
            }
        }
    }
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Node")
            .field("id", &self.id)
            .field("cluster", &self.cluster)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::RequestId;
    use crate::testing::COUNTER;

    fn cluster(depth: u8, members: &[u64]) -> Cluster {
        Cluster {
            nodes: members
                .iter()
                .map(|id| (*id, "127.0.0.1:0".parse().unwrap()))
                .collect(),
            depth,
        }
    }

    #[test]
    fn collecting_peer_messages_cannot_reset_the_state_reply_budget() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = Node::open(dir.path(), 1, cluster(0, &[1])).unwrap();
        node.add(AgentId(1), TenantId(1), &Template::new(COUNTER))
            .unwrap();
        for _ in 0..40 {
            node.tick().unwrap();
            node.propose().unwrap();
        }
        node.read_bytes = MAX_READ_BYTES;
        node.receive(1, Request::State(AgentId(1))).unwrap();
        node.propose().unwrap();
        node.take_messages();
        assert_eq!(node.read_bytes, MAX_READ_BYTES);
        assert_eq!(node.take_replies(), [(1, Reply::Busy)]);
        node.receive(2, Request::State(AgentId(1))).unwrap();
        node.propose().unwrap();
        assert_eq!(node.take_replies(), [(2, Reply::State(State::new()))]);
    }

    #[test]
    fn excessive_depth_never_creates_a_log() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Node::open(dir.path(), 1, cluster(MAX_DEPTH + 1, &[1])).is_err());
        assert!(!dir.path().join("journal").exists());
    }

    #[test]
    fn a_lone_input_excludes_old_receipts_grants_and_multiple_senders() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = Node::open(dir.path(), 1, cluster(0, &[1])).unwrap();
        let id = AgentId(1);
        node.add(id, TenantId(1), &Template::new(COUNTER)).unwrap();
        node.runtime(id).campaign().unwrap();
        node.propose().unwrap();
        node.receive(
            1,
            Request::Grant {
                holder: id,
                target: id,
            },
        )
        .unwrap();
        assert_eq!(node.held.len(), 1);
        assert_eq!(node.lone_input_since(0), None);
        node.propose().unwrap();
        node.take_replies();
        let previous = node.tokens;
        let send = |request| Request::Send {
            agent: id,
            request: RequestId(request),
            event: vec![7],
        };
        node.receive(1, send(1)).unwrap();
        assert_eq!(node.lone_input_since(previous), Some(id));
        assert_eq!(node.lone_input_since(node.tokens), None);
        node.receive(2, send(2)).unwrap();
        assert_eq!(node.lone_input_since(previous), None);
    }

    #[test]
    fn duplicate_retries_cannot_grow_the_receipt_queue_without_bound() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = Node::open(dir.path(), 1, cluster(0, &[1])).unwrap();
        node.add(AgentId(1), TenantId(1), &Template::new(COUNTER))
            .unwrap();
        for _ in 0..40 {
            node.tick().unwrap();
            node.propose().unwrap();
        }
        for _ in 0..=MAX_RECEIPTS {
            node.receive(
                1,
                Request::Send {
                    request: RequestId(1),
                    agent: AgentId(1),
                    event: Vec::new(),
                },
            )
            .unwrap();
        }
        assert_eq!(node.held.len(), MAX_RECEIPTS);
        assert_eq!(node.take_replies(), [(1, Reply::Busy)]);
        node.propose().unwrap();
        assert_eq!(node.take_replies().len(), MAX_RECEIPTS);
        assert!(node.held.is_empty());
    }

    #[test]
    fn a_journal_belongs_to_one_node_and_topology() {
        let dir = tempfile::tempdir().unwrap();
        let open = |id, depth, members: &[u64]| Node::open(dir.path(), id, cluster(depth, members));
        let members = &[1, 2, 3];
        drop(open(1, 0, members).unwrap());
        assert!(open(2, 0, members).is_err());
        assert!(open(1, 1, members).is_err());
        assert!(open(1, 0, &[1, 2]).is_err());
        open(1, 0, members).unwrap();
    }

    #[test]
    fn legacy_or_missing_node_logs_cannot_start_a_new_history() {
        let dir = tempfile::tempdir().unwrap();
        for file in ["partition-0", "partition-0.store"] {
            let path = dir.path().join(file);
            fs::create_dir(&path).unwrap();
            fs::write(path.join(file), b"legacy").unwrap();
            assert!(Node::open(&path, 1, cluster(0, &[1])).is_err());
            assert!(!path.join("journal").exists());
        }
    }

    pub(super) fn elected_nodes(path: &Path) -> BTreeMap<u64, Node> {
        let mut nodes: BTreeMap<_, _> = (1..=3)
            .map(|id| {
                let mut node =
                    Node::open(&path.join(id.to_string()), id, cluster(0, &[1, 2, 3])).unwrap();
                node.add(AgentId(1), TenantId(1), &Template::new(COUNTER))
                    .unwrap();
                (id, node)
            })
            .collect();
        for _ in 0..60 {
            let mut sent = Vec::new();
            for node in nodes.values_mut() {
                node.tick().unwrap();
                node.propose().unwrap();
                sent.extend(node.take_messages());
            }
            for (to, request) in sent {
                nodes.get_mut(&to).unwrap().receive(0, request).unwrap();
            }
        }
        nodes
    }

    #[test]
    fn only_durable_receipts_can_leave_before_the_next_sync() {
        let dir = tempfile::tempdir().unwrap();
        let mut nodes = elected_nodes(dir.path());
        let id = nodes
            .values()
            .find(|n| n.serves(Partition::ALL).is_some())
            .unwrap()
            .id;
        let mut leader = nodes.remove(&id).unwrap();
        let send = |id| Request::Send {
            request: RequestId(id),
            agent: AgentId(1),
            event: vec![],
        };
        leader.receive(1, send(1)).unwrap();
        leader.propose().unwrap();
        leader.collect_receipts();
        assert!(
            leader.replies.is_empty(),
            "local sync alone is insufficient"
        );

        let (peer, append) = leader.take_messages().into_iter().find(|(_, request)| {
            matches!(request, Request::Raft(_, message) if !message.entries.is_empty())
        }).unwrap();
        let follower = nodes.get_mut(&peer).unwrap();
        follower.receive(0, append).unwrap();
        follower.propose().unwrap();
        for (to, reply) in follower.take_messages() {
            if to == id {
                leader.receive(0, reply).unwrap();
            }
        }

        leader.receive(2, send(2)).unwrap();
        leader.collect_receipts();
        assert_eq!(mem::take(&mut leader.replies), [(1, Reply::Done)]);
        assert_eq!(leader.held.len(), 1);
        leader.journal.as_mut().unwrap().fail_next_write();
        assert!(leader.propose().is_err());
        assert!(leader.take_replies().is_empty());
    }

    #[test]
    fn a_leader_can_replicate_before_sync_but_cannot_ack_a_failed_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut nodes = elected_nodes(dir.path());
        let leader = nodes
            .values_mut()
            .find(|node| node.serves(Partition::ALL).is_some())
            .unwrap();
        leader
            .receive(
                1,
                Request::Send {
                    request: RequestId(1),
                    agent: AgentId(1),
                    event: b"new".to_vec(),
                },
            )
            .unwrap();
        leader.journal.as_mut().unwrap().fail_next_write();
        let mut early = Vec::new();
        let result = leader.propose_with(|_, request| {
            let Request::Raft(_, message) = request else {
                panic!("only raft can be sent early")
            };
            assert_eq!(message.msg_type(), raft::eraftpb::MessageType::MsgAppend);
            early.push(message.entries.len());
            true
        });
        assert!(result.is_err());
        assert!(early.iter().sum::<usize>() > 0);
        assert!(leader.take_replies().is_empty());
        assert!(matches!(leader.propose(), Err(Error::Stopped)));
    }

    #[test]
    fn a_failed_write_stops_every_partition() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = Node::open(dir.path(), 1, cluster(1, &[1])).unwrap();
        node.journal.as_mut().unwrap().fail_next_write();
        for _ in 0..40 {
            node.tick().unwrap();
            if node.propose().is_err() {
                break;
            }
        }
        assert!(matches!(node.propose(), Err(Error::Stopped)));
        assert!(matches!(node.tick(), Err(Error::Stopped)));
        assert!(matches!(node.state(AgentId(1)), Err(Error::Stopped)));
        assert!(node.take_messages().is_empty());
        assert!(node.take_replies().is_empty());
    }

    #[test]
    fn limited_dispatch_rotates_between_busy_partitions() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = Node::open(dir.path(), 1, cluster(1, &[1])).unwrap();
        let template = Template::new(COUNTER);
        for _ in 0..40 {
            node.tick().unwrap();
            node.propose().unwrap();
        }
        for partition in Partition::all(1) {
            for agent in (1..).map(AgentId).filter(|id| partition.holds(*id)).take(2) {
                node.add(agent, TenantId(1), &template).unwrap();
                node.receive(
                    1,
                    Request::Send {
                        request: RequestId(agent.0.into()),
                        agent,
                        event: Vec::new(),
                    },
                )
                .unwrap();
            }
        }
        node.propose().unwrap();
        assert!(node.take_up_to(0).unwrap().is_empty());
        for partition in Partition::all(1).chain(Partition::all(1)) {
            let jobs = node.take_up_to(1).unwrap();
            assert_eq!(jobs.len(), 1);
            assert!(partition.holds(jobs[0].agent));
        }
        assert!(node.take_jobs().unwrap().is_empty());
    }
}
