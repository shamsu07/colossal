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
//! A fault moves leaders, and Raft never moves them back. So each partition prefers a node, taken in
//! turn from the cluster's ids, and every `BALANCE` ticks a node hands the partitions it leads to
//! the nodes they prefer, as Kafka does with preferred replicas.
//!
//! A client hears that its input was taken only once it has committed (see [`Runtime::receipt`]).
//! A state request waits until a quorum confirms the leader and that leader has applied the
//! committed log through the read index. Reads in one batch share a round of heartbeats.
//!
//! The partitions share one journal, so that one sync makes durable what all of them wrote since
//! the last (L2-D2). [`Node::propose`] syncs, once the caller has handed the node what arrived: the
//! more that arrives between syncs, the more each one carries, as in a group commit.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::ops::Range;
use std::path::Path;
use std::time::Instant;
use std::{fmt, fs, mem};

use raft::raw_node::is_local_msg;

use crate::agent::{AgentId, Answer, Call, Job, State, Template, TenantId};
use crate::journal::{Journal, Next};
use crate::partition::{Mail, Partition};
use crate::runtime::{Receipt, Runtime};
use crate::worker::Room;
use crate::{Error, Result};

mod auth;
mod buffer;
mod client;
mod connection;
mod previews;
mod server;
mod timing;
mod transfer;
mod wire;
mod writer;

pub use client::Client;
pub use wire::{Reply, Request};

const RESEND: u64 = 10;
const BALANCE: u64 = 300;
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
    /// The TCP writer owns the journal while a batch goes alone.
    journal: Option<Box<Journal>>,
    /// Groups whose new store is durable, for the next batch.
    prepared: Vec<writer::Group>,
    /// The journal's next file, once ready and until the journal is back from the writer.
    next: Option<Next>,
    /// The batches that the TCP writer has, by number, oldest first.
    syncing: Range<usize>,
    /// When another may join them.
    next_sync: Instant,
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
    /// The bytes of state and previews in `replies`.
    read_bytes: usize,
    previews: previews::Previews,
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
            prepared: Vec::new(),
            next: None,
            syncing: 0..0,
            next_sync: Instant::now(),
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
            previews: previews::Previews::default(),
        })
    }

    /// Keeps at most about `bytes` of history on disk, an equal share for each partition, by deleting
    /// the oldest. Without this a node keeps all of it. [`replay`](crate::replay) needs all of it, so
    /// leave one node of the cluster without a bound.
    pub fn keep_history(&mut self, bytes: u64) {
        let share = bytes / self.partitions.len() as u64;
        for runtime in self.partitions.values_mut() {
            runtime.keep_history(share);
        }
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
        let can_sync = self.can_sync();
        let preferred = self.cluster.nodes.keys().cycle();
        for ((partition, runtime), &preferred) in self.partitions.iter_mut().zip(preferred) {
            // A stalled follower must not accumulate elections behind a
            // second unsynced Ready. Leaders still check their quorum.
            if runtime.store().is_none()
                || (!can_sync && !runtime.is_serving() && runtime.queued_for_disk())
            {
                continue;
            }
            // One at a time, so that a node doesn't lose or gain all its load at once.
            let turn = self.ticks + partition.prefix * RESEND;
            if preferred != self.id && turn.is_multiple_of(BALANCE) {
                runtime.hand_over(preferred);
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
            Request::Preview {
                agent,
                stream,
                from,
            } => {
                let reply = self.show_preview(agent, stream, from);
                let reply = self.reply_or_refuse(agent, reply);
                self.replies.push((connection, reply));
            }
        }
        Ok(())
    }

    /// Steps for workers to run, from every partition this node serves (see
    /// [`Runtime::take_jobs`]).
    pub fn take_jobs(&mut self) -> Result<Vec<Job>> {
        self.take_within(Room::unlimited())
    }

    /// Resume after the last partition served. A busy partition may fill a batch, never all
    /// future batches while another partition has work.
    fn take_within(&mut self, mut room: Room) -> Result<Vec<Job>> {
        self.check_running()?;
        self.stopped = true;
        let mut jobs = Vec::new();
        let count = self.partitions.len() as u64;
        let first = self.next_partition;
        for prefix in (first..count).chain(0..first) {
            let partition = Partition {
                depth: self.cluster.depth,
                prefix,
            };
            let runtime = self
                .partitions
                .get_mut(&partition)
                .expect("a node holds every partition");
            let taken = runtime.take_within(&mut room)?;
            if !taken.is_empty() {
                self.next_partition = (prefix + 1) % count;
            }
            jobs.extend(taken);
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
            for runtime in self.partitions.values_mut() {
                runtime.finish_checkpoint()?;
            }
            let mut batch = self.take_batch();
            if batch.is_empty() {
                break;
            }
            for install in batch.iter_mut().filter_map(|group| group.install.as_mut()) {
                install.prepare()?;
            }
            let journal = self.journal.as_mut().ok_or(Error::Stopped)?;
            writer::commit(&mut batch, journal)?;
            calls.extend(self.persisted(batch)?);
        }
        self.stopped = false;
        Ok(calls)
    }

    /// Whether a batch can start now, beside those that the writer has or alone.
    fn can_sync(&self) -> bool {
        self.syncing.is_empty()
            || self.syncing.len() < writer::SYNCS
                && !self.must_sync_alone()
                && Instant::now() >= self.next_sync
    }

    fn must_sync_alone(&self) -> bool {
        !self.prepared.is_empty() || !self.journal.as_ref().is_some_and(|it| it.has_room())
    }

    fn check_running(&self) -> Result<()> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        Ok(())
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

    /// What each group has to write.
    fn take_batch(&mut self) -> Vec<writer::Group> {
        let mut batch = Vec::new();
        for (&partition, runtime) in &mut self.partitions {
            let (writes, install) = runtime.take_writes();
            if !writes.is_empty() {
                batch.push(writer::Group {
                    partition,
                    writes,
                    install,
                });
            }
        }
        batch
    }

    fn persisted(&mut self, batch: Vec<writer::Group>) -> Result<Vec<Call>> {
        let mut calls = Vec::new();
        for group in batch {
            let runtime = self.partitions.get_mut(&group.partition);
            let runtime = runtime.expect("local group");
            if let Some(install) = group.install {
                runtime.return_store(install);
            }
            calls.extend(runtime.persisted()?);
        }
        Ok(calls)
    }

    /// Inspect a call that needs reconciliation on the serving replica. This diagnostic is
    /// local. Supply a verified provider result with [`Node::resume`], or what went wrong with
    /// [`Node::fail`], and propose it.
    pub fn uncertain_call(&mut self, id: AgentId) -> Result<Option<Call>> {
        self.check_running()?;
        self.runtime(id).uncertain_call(id)
    }

    /// Delivers the result of `call`. A late or repeated one is dropped, and if this node has lost
    /// the lead, a new leader can reissue a call unless a pause or result committed.
    pub fn resume(&mut self, call: &Call, result: &[u8]) -> Result<()> {
        self.check_running()?;
        match self.runtime(call.agent).resume(call, result) {
            Ok(()) | Err(Error::NotWaiting { .. } | Error::NotServing) => {
                self.previews.remove(call.id);
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    /// Tells the agent that `call` failed, as [`Runtime::fail`] does, and drops a late failure as
    /// [`Node::resume`] drops a late result.
    pub fn fail(&mut self, call: &Call, reason: &str) -> Result<()> {
        self.check_running()?;
        match self.runtime(call.agent).fail(call, reason) {
            Ok(()) | Err(Error::NotWaiting { .. } | Error::NotServing) => {
                self.previews.remove(call.id);
                Ok(())
            }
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
        self.partitions[&partition].state(id)
    }

    /// The connections with an answer to come.
    fn waiting(&self) -> BTreeSet<u64> {
        let receipts = self.held.values().map(|(connection, ..)| *connection);
        let reads = self.reads.values().flat_map(|reads| &reads.queue);
        receipts.chain(reads.map(|read| read.connection)).collect()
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
            while let Some(read) = reads.queue.front() {
                let reply = if !runtime.is_serving() || runtime.term() != read.term {
                    Reply::NotLeader(runtime.leader())
                } else if read.token <= runtime.confirmed_read() {
                    if self.read_bytes > MAX_READ_BYTES - crate::agent::MAX_STATE {
                        Reply::Busy
                    } else {
                        match runtime.state(read.agent) {
                            Ok(state) => {
                                self.read_bytes += state
                                    .iter()
                                    .map(|(k, v)| crate::agent::pair_footprint(k, v))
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
mod tests;
