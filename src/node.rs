//! A node process: its replica of every partition, and the TCP connections that carry Raft
//! messages and mail between nodes and serve clients.
//!
//! A node runs on one thread. It waits on its sockets until the next tick, hands what arrives to
//! its partitions, runs their agents, and sends what they produce, framed as in `record`. Peers
//! aren't authenticated yet, so a node trusts whoever connects: run a cluster on a private network.
//!
//! There is no controller yet (L3-D2), so nodes pick leaders themselves. A follower counts the
//! ticks since it last heard from its partition's leader or voted. After `FAILOVER` ticks the next node in
//! line after the leader campaigns, after twice as many the one after it, and so on. With no
//! leader known, the line starts at the partition's preferred node. Raft's heartbeats repair lost
//! messages, and sending what is unacknowledged again every `RESEND` ticks repairs lost mail.
//!
//! A client hears that its input was taken only once it has committed (see [`Runtime::receipt`]).

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};
use std::{fmt, fs};

use raft::raw_node::is_local_msg;
use rustix::event::{self, PollFd, PollFlags, Timespec};
use rustix::io::Errno;

use crate::agent::{AgentId, Template, TenantId};
use crate::gateway::Gateway;
use crate::partition::{Mail, Partition};
use crate::record::put_bytes;
use crate::runtime::{Receipt, Runtime};
use crate::{Error, Result};

mod client;
mod wire;

pub use client::Client;
use wire::{Reply, Request};

const TICK: Duration = Duration::from_millis(20);
const FAILOVER: u64 = 50;
const RESEND: u64 = 50;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(200);
/// How long to wait before connecting again to a peer that refused.
const RECONNECT: Duration = Duration::from_secs(1);
/// Bounds what a peer or client can make a node allocate.
const MAX_FRAME: u64 = 64 << 20;
/// A connection with more than this waiting to be sent is given up on.
const MAX_UNSENT: usize = 64 << 20;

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
    /// Ticks since each partition last heard from a leader, or this node voted or campaigned.
    quiet: BTreeMap<Partition, u64>,
    gateway: Gateway,
    listener: TcpListener,
    /// Connections from peers and clients, by a number of our own.
    accepted: BTreeMap<u64, Connection>,
    connections: u64,
    /// Replies waiting on a receipt, by its token, and the connection they go to.
    replies: BTreeMap<u64, (u64, Reply)>,
    tokens: u64,
    /// Connections to peers, opened when there is something to send.
    peers: BTreeMap<u64, Connection>,
    refused: BTreeMap<u64, Instant>,
}

struct Connection {
    stream: TcpStream,
    received: Vec<u8>,
    unsent: Vec<u8>,
}

impl Node {
    /// Opens node `id` of `cluster`, with its journals in `dir`, and listens at its address. Agents
    /// run in `worker` (see [`Runtime::open`]), and their calls go to `gateway`.
    pub fn open(
        dir: &Path,
        id: u64,
        cluster: Cluster,
        worker: &Path,
        gateway: Gateway,
    ) -> Result<Self> {
        let address = cluster.nodes.get(&id).ok_or(Error::NotMember(id))?;
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        fs::create_dir_all(dir)?;
        let members: Vec<u64> = cluster.nodes.keys().copied().collect();
        let mut partitions = BTreeMap::new();
        for partition in Partition::all(cluster.depth) {
            let path = dir.join(format!("partition-{}", partition.prefix));
            let runtime = Runtime::open(&path, partition, id, &members, worker)?;
            partitions.insert(partition, runtime);
        }
        Ok(Self {
            id,
            cluster,
            partitions,
            quiet: BTreeMap::new(),
            gateway,
            listener,
            accepted: BTreeMap::new(),
            connections: 0,
            replies: BTreeMap::new(),
            tokens: 0,
            peers: BTreeMap::new(),
            refused: BTreeMap::new(),
        })
    }

    /// Adds agent `id` to its partition (see [`Runtime::add`]). Every node must add the same
    /// agents.
    pub fn add(&mut self, id: AgentId, tenant: TenantId, template: &Template) -> Result<()> {
        self.runtime(id).add(id, tenant, template)
    }

    /// Serves until a partition fails, which stops the node (see [`Error::Stopped`]).
    pub fn serve(&mut self) -> Result<()> {
        let mut next = Instant::now() + TICK;
        let mut ticks = 0_u64;
        loop {
            self.wait(next)?;
            if Instant::now() >= next {
                next += TICK;
                ticks += 1;
                self.tick(ticks.is_multiple_of(RESEND))?;
            }
            self.run()?;
            self.send();
        }
    }

    fn runtime(&mut self, agent: AgentId) -> &mut Runtime {
        let partition = Partition::of(agent, self.cluster.depth);
        self.partitions
            .get_mut(&partition)
            .expect("a node holds every partition")
    }

    /// Waits until something arrives or `deadline` passes, then takes in what has arrived.
    fn wait(&mut self, deadline: Instant) -> Result<()> {
        let left = deadline.saturating_duration_since(Instant::now());
        let left = Timespec::try_from(left).map_err(io::Error::other)?;
        let mut sockets = vec![PollFd::new(&self.listener, PollFlags::IN)];
        for connection in self.accepted.values().chain(self.peers.values()) {
            let mut ready = PollFlags::IN;
            if !connection.unsent.is_empty() {
                ready |= PollFlags::OUT;
            }
            sockets.push(PollFd::new(&connection.stream, ready));
        }
        match event::poll(&mut sockets, Some(&left)) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(err) => return Err(io::Error::from(err).into()),
        }
        drop(sockets);

        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Ok(connection) = Connection::new(stream) {
                        self.connections += 1;
                        self.accepted.insert(self.connections, connection);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                // Out of descriptors, say: the peer will try again.
                Err(_) => break,
            }
        }
        let ids: Vec<u64> = self.accepted.keys().copied().collect();
        for id in ids {
            let connection = self.accepted.get_mut(&id).expect("listed above");
            let mut open = connection.receive();
            for frame in connection.frames() {
                let request = frame.and_then(|frame| Request::decode(&frame).ok());
                let Some(request) = request else {
                    open = false;
                    break;
                };
                self.handle(id, request)?;
            }
            if !open {
                self.accepted.remove(&id);
            }
        }
        // Peers never answer on our connections, so reading only tells when one closes.
        self.peers.retain(|_, connection| {
            let open = connection.receive();
            connection.received.clear();
            open
        });
        Ok(())
    }

    fn handle(&mut self, connection: u64, request: Request) -> Result<()> {
        match request {
            Request::Raft(partition, message) => {
                let from = message.from;
                let is_peer = message.to == self.id
                    && from != self.id
                    && self.cluster.nodes.contains_key(&from)
                    && !is_local_msg(message.msg_type());
                if is_peer && let Some(runtime) = self.partitions.get_mut(&partition) {
                    runtime.receive(*message)?;
                    // As in Raft, a vote restarts the count too, so a node doesn't campaign
                    // against the one it has just voted for.
                    if runtime.backs(from) {
                        self.quiet.insert(partition, 0);
                    }
                }
            }
            Request::Mail(mail) => self.deliver(mail),
            Request::Send(agent, event) => {
                let taken = self.runtime(agent).send(agent, &event);
                self.reply_once_committed(connection, agent, taken.map(|()| Reply::Done));
            }
            Request::Grant { holder, target } => {
                let taken = self.runtime(holder).grant(holder, target);
                self.reply_once_committed(connection, holder, taken.map(Reply::Granted));
            }
            Request::State(agent) => {
                let runtime = self.runtime(agent);
                let state = if runtime.is_serving() {
                    let state = runtime.state(agent).ok_or(Error::NoAgent(agent));
                    state.map(|state| Reply::State(state.clone()))
                } else {
                    Err(Error::NotServing)
                };
                let reply = self.reply_or_refuse(agent, state);
                self.reply(connection, &reply);
            }
        }
        Ok(())
    }

    fn reply_once_committed(&mut self, connection: u64, agent: AgentId, taken: Result<Reply>) {
        match taken {
            Ok(reply) => {
                self.tokens += 1;
                let token = self.tokens;
                self.runtime(agent).receipt(token);
                self.replies.insert(token, (connection, reply));
            }
            Err(err) => {
                let reply = self.reply_or_refuse(agent, Err(err));
                self.reply(connection, &reply);
            }
        }
    }

    fn reply_or_refuse(&mut self, agent: AgentId, answer: Result<Reply>) -> Reply {
        match answer {
            Ok(reply) => reply,
            Err(Error::NotServing) => Reply::NotLeader(self.runtime(agent).leader()),
            Err(err) => Reply::Failed(err.to_string()),
        }
    }

    fn reply(&mut self, connection: u64, reply: &Reply) {
        if let Some(connection) = self.accepted.get_mut(&connection) {
            connection.send(&reply.encode());
        }
    }

    /// Mail that a partition doesn't take now is sent again later.
    fn deliver(&mut self, mail: Mail) {
        if let Some(runtime) = self.partitions.get_mut(&mail.to()) {
            let _ = runtime.deliver(mail);
        }
    }

    fn tick(&mut self, resend: bool) -> Result<()> {
        let nodes: Vec<u64> = self.cluster.nodes.keys().copied().collect();
        let count = u64::try_from(nodes.len()).expect("a node count fits a u64");
        let place = |node| {
            let place = nodes.iter().position(|&each| each == node).unwrap_or(0);
            u64::try_from(place).expect("a node count fits a u64")
        };
        for (partition, runtime) in &mut self.partitions {
            runtime.tick()?;
            if resend {
                runtime.resend();
            }
            let quiet = self.quiet.entry(*partition).or_default();
            if runtime.leader() == Some(self.id) {
                *quiet = 0;
                continue;
            }
            *quiet += 1;
            let first = match runtime.leader() {
                Some(leader) => place(leader) + 1,
                None => partition.prefix % count,
            };
            let rank = (place(self.id) + count - first % count) % count + 1;
            if *quiet >= FAILOVER * rank {
                *quiet = 0;
                runtime.campaign()?;
            }
        }
        Ok(())
    }

    /// Runs each partition this node serves, and makes the calls its agents wait on. A call blocks
    /// the node until it returns.
    fn run(&mut self) -> Result<()> {
        for runtime in self.partitions.values_mut() {
            if !runtime.is_serving() {
                continue;
            }
            for call in runtime.run()? {
                match self.gateway.call(&call) {
                    Ok(result) => match runtime.resume(&call, &result) {
                        Ok(()) | Err(Error::NotWaiting { .. } | Error::NotServing) => {}
                        Err(err) => return Err(err),
                    },
                    // The call stays pending: a new leader makes it again.
                    Err(err) => eprintln!(
                        "node {}: a call of agent {} failed: {err}",
                        self.id, call.agent
                    ),
                }
            }
        }
        Ok(())
    }

    /// Sends what the partitions have produced, and as much as the network takes now.
    fn send(&mut self) {
        let mut messages = Vec::new();
        let mut mail = Vec::new();
        let mut receipts = Vec::new();
        for (&partition, runtime) in &mut self.partitions {
            let taken = runtime.take_messages();
            messages.extend(taken.into_iter().map(|message| (partition, message)));
            mail.extend(runtime.take_mail());
            receipts.extend(runtime.take_receipts());
        }
        for receipt in receipts {
            let (token, committed) = match receipt {
                Receipt::Committed(token) => (token, true),
                Receipt::Unknown(token) => (token, false),
            };
            if let Some((connection, reply)) = self.replies.remove(&token) {
                let reply = if committed { reply } else { Reply::Unknown };
                self.reply(connection, &reply);
            }
        }
        for (partition, message) in messages {
            let to = message.to;
            self.send_to(to, &Request::Raft(partition, Box::new(message)));
        }
        for mail in mail {
            match self.partitions.get(&mail.to()).and_then(Runtime::leader) {
                Some(leader) if leader == self.id => self.deliver(mail),
                Some(leader) => self.send_to(leader, &Request::Mail(mail)),
                None => {}
            }
        }
        self.accepted.retain(|_, connection| connection.flush());
        self.peers.retain(|_, connection| connection.flush());
    }

    /// Drops `request` if the peer can't be reached; Raft and resent mail make up for it.
    fn send_to(&mut self, peer: u64, request: &Request) {
        if !self.peers.contains_key(&peer) {
            if self
                .refused
                .get(&peer)
                .is_some_and(|at| at.elapsed() < RECONNECT)
            {
                return;
            }
            let Some(address) = self.cluster.nodes.get(&peer) else {
                return;
            };
            let connected =
                TcpStream::connect_timeout(address, CONNECT_TIMEOUT).and_then(Connection::new);
            let Ok(connection) = connected else {
                self.refused.insert(peer, Instant::now());
                return;
            };
            self.peers.insert(peer, connection);
        }
        if let Some(connection) = self.peers.get_mut(&peer) {
            connection.send(&request.encode());
        }
    }
}

impl Connection {
    fn new(stream: TcpStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream,
            received: Vec::new(),
            unsent: Vec::new(),
        })
    }

    /// Reads what has arrived. False once the other end has closed or the connection broke.
    fn receive(&mut self) -> bool {
        let mut buffer = [0; 16 << 10];
        loop {
            match self.stream.read(&mut buffer) {
                Ok(0) => return false,
                Ok(read) => self.received.extend(&buffer[..read]),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return true,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
    }

    /// The whole frames received so far. `None` for a frame too large to take, which ends the
    /// connection.
    fn frames(&mut self) -> Vec<Option<Vec<u8>>> {
        let mut frames = Vec::new();
        let mut at = 0;
        while let Some(len) = self.received[at..].first_chunk() {
            let len = u64::from_le_bytes(*len);
            let Some(len) = usize::try_from(len).ok().filter(|_| len <= MAX_FRAME) else {
                frames.push(None);
                break;
            };
            let Some(frame) = self.received.get(at + 8..at + 8 + len) else {
                break;
            };
            frames.push(Some(frame.to_vec()));
            at += 8 + len;
        }
        self.received.drain(..at);
        frames
    }

    fn send(&mut self, frame: &[u8]) {
        put_bytes(&mut self.unsent, frame);
    }

    /// Writes what the network takes now. False if the connection broke, or too much waits.
    fn flush(&mut self) -> bool {
        while !self.unsent.is_empty() {
            match self.stream.write(&self.unsent) {
                Ok(0) => return false,
                Ok(written) => {
                    self.unsent.drain(..written);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        self.unsent.len() <= MAX_UNSENT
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
