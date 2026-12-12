//! A node: its replica of every partition, and what it says to other nodes and to clients.
//!
//! `Node` does no I/O, as `Runtime` doesn't. Its caller hands it what arrives, ticks its clock,
//! runs its agents' steps in workers, makes their calls, and delivers what it sends, which may be
//! lost, repeated or reordered. `server` is that caller over TCP, and tests drive it over a
//! simulated network.
//!
//! Each partition's group elects its leader as its clock runs (see `replica`), and Raft's
//! heartbeats repair lost messages. Sending what is unacknowledged again every `RESEND` ticks
//! repairs lost mail.
//!
//! A client hears that its input was taken only once it has committed (see [`Runtime::receipt`]).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::{fmt, fs, mem};

use raft::raw_node::is_local_msg;

use crate::agent::{AgentId, Answer, Call, Job, State, Template, TenantId};
use crate::partition::{Mail, Partition};
use crate::runtime::{Receipt, Runtime};
use crate::{Error, Result};

mod client;
mod server;
mod wire;

pub use client::Client;
pub use wire::{Reply, Request};

const RESEND: u64 = 10;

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
    partitions: BTreeMap<Partition, Runtime>,
    next_partition: u64,
    ticks: u64,
    /// Replies waiting on a receipt, by its token, and the connection they go to.
    held: BTreeMap<u64, (u64, Reply)>,
    tokens: u64,
    messages: Vec<(u64, Request)>,
    replies: Vec<(u64, Reply)>,
}

impl Node {
    /// Opens node `id` of `cluster`, with its journals in `dir`.
    pub fn open(dir: &Path, id: u64, cluster: Cluster) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let members: Vec<u64> = cluster.nodes.keys().copied().collect();
        let mut partitions = BTreeMap::new();
        for partition in Partition::all(cluster.depth) {
            let path = dir.join(format!("partition-{}", partition.prefix));
            let runtime = Runtime::open(&path, partition, id, &members)?;
            partitions.insert(partition, runtime);
        }
        Ok(Self {
            id,
            cluster,
            partitions,
            next_partition: 0,
            ticks: 0,
            held: BTreeMap::new(),
            tokens: 0,
            messages: Vec::new(),
            replies: Vec::new(),
        })
    }

    /// Adds agent `id` to its partition (see [`Runtime::add`]). Every node must add the same
    /// agents.
    pub fn add(&mut self, id: AgentId, tenant: TenantId, template: &Template) -> Result<()> {
        self.runtime(id).add(id, tenant, template)
    }

    pub fn tick(&mut self) -> Result<()> {
        self.ticks += 1;
        for runtime in self.partitions.values_mut() {
            runtime.tick()?;
            if self.ticks.is_multiple_of(RESEND) {
                runtime.resend();
            }
        }
        Ok(())
    }

    /// Takes `request`, which arrived on `connection`, a number of the caller's that replies to it
    /// go back to.
    pub fn receive(&mut self, connection: u64, request: Request) -> Result<()> {
        match request {
            Request::Raft(partition, message) => {
                let from = message.from;
                let is_peer = message.to == self.id
                    && from != self.id
                    && self.cluster.nodes.contains_key(&from)
                    && !is_local_msg(message.msg_type());
                if is_peer && let Some(runtime) = self.partitions.get_mut(&partition) {
                    runtime.receive(*message)?;
                }
            }
            Request::Mail(mail) => self.deliver(mail),
            Request::Send {
                request,
                agent,
                event,
            } => {
                let taken = self.runtime(agent).send_once(request, agent, &event);
                self.reply_once_committed(connection, agent, taken.map(|()| Reply::Done));
            }
            Request::Grant { holder, target } => {
                let taken = match self.runtime(target).tenant(target) {
                    Some(tenant) => self.runtime(holder).grant(holder, target, tenant),
                    None => Err(Error::NoAgent(target)),
                };
                self.reply_once_committed(connection, holder, taken.map(Reply::Granted));
            }
            Request::State(agent) => {
                let runtime = self.runtime(agent);
                let state = if runtime.is_serving() {
                    runtime.state(agent).map(Reply::State)
                } else {
                    Err(Error::NotServing)
                };
                let reply = self.reply_or_refuse(agent, state);
                self.replies.push((connection, reply));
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
        Ok(jobs)
    }

    /// See [`Runtime::finish`].
    pub fn finish(&mut self, answer: Answer) {
        self.runtime(answer.agent).finish(answer);
    }

    /// Proposes each partition this node serves (see [`Runtime::propose`]), and returns the calls
    /// its agents wait on.
    pub fn propose(&mut self) -> Result<Vec<Call>> {
        let mut calls = Vec::new();
        for runtime in self.partitions.values_mut() {
            if runtime.is_serving() {
                calls.extend(runtime.propose()?);
            }
        }
        Ok(calls)
    }

    /// Delivers the result of `call`. A late or repeated one is dropped, and if this node has lost
    /// the lead, the new leader makes the call again.
    pub fn resume(&mut self, call: &Call, result: &[u8]) -> Result<()> {
        match self.runtime(call.agent).resume(call, result) {
            Ok(()) | Err(Error::NotWaiting { .. } | Error::NotServing) => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Requests for other nodes, by node.
    pub fn take_messages(&mut self) -> Vec<(u64, Request)> {
        self.collect();
        mem::take(&mut self.messages)
    }

    /// Replies for clients, by connection.
    pub fn take_replies(&mut self) -> Vec<(u64, Reply)> {
        self.collect();
        mem::take(&mut self.replies)
    }

    /// Agent `id`'s state as this node has applied it.
    pub fn state(&self, id: AgentId) -> Result<State> {
        let partition = Partition::of(id, self.cluster.depth);
        self.partitions[&partition].state(id)
    }

    /// The term in which this node serves `partition`'s lead, if it does.
    pub fn serves(&self, partition: Partition) -> Option<u64> {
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
                self.runtime(agent).receipt(token);
                self.held.insert(token, (connection, reply));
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

    /// Gathers what the partitions have produced: Raft messages, mail for each partition's leader,
    /// and replies whose input has committed.
    fn collect(&mut self) {
        let mut mail = Vec::new();
        let mut receipts = Vec::new();
        for (&partition, runtime) in &mut self.partitions {
            for message in runtime.take_messages() {
                let to = message.to;
                self.messages
                    .push((to, Request::Raft(partition, Box::new(message))));
            }
            mail.extend(runtime.take_mail());
            receipts.extend(runtime.take_receipts());
        }
        for receipt in receipts {
            let (token, committed) = match receipt {
                Receipt::Committed(token) => (token, true),
                Receipt::Unknown(token) => (token, false),
            };
            if let Some((connection, reply)) = self.held.remove(&token) {
                let reply = if committed { reply } else { Reply::Unknown };
                self.replies.push((connection, reply));
            }
        }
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
