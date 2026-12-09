use std::collections::BTreeMap;
use std::net::TcpStream;
use std::thread;
use std::time::Duration;

use super::Cluster;
use super::server::{CONNECT_TIMEOUT, MAX_FRAME};
use super::wire::{Reply, Request};
use crate::agent::{AgentId, Handle, State};
use crate::partition::Partition;
use crate::record::{RequestId, read_frame, write_frame};
use crate::{Error, Result};

/// How long a client looks for a partition's leader, in tries a pause apart, before it gives up.
const TRIES: u32 = 200;
const PAUSE: Duration = Duration::from_millis(50);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Sends requests to the leaders of a [`Cluster`]'s partitions, finding them as it goes.
///
/// A request that reached a node which then failed to answer is asked again elsewhere if that is
/// safe: a read, or a send, which carries a request id. Otherwise it fails with
/// [`Error::OutcomeUnknown`].
#[derive(Debug)]
pub struct Client {
    cluster: Cluster,
    leaders: BTreeMap<Partition, u64>,
}

impl Client {
    pub fn new(cluster: Cluster) -> Self {
        Self {
            cluster,
            leaders: BTreeMap::new(),
        }
    }

    /// Queues `event` for agent `id` once (see [`Runtime::send_once`](crate::Runtime::send_once)),
    /// returning once it has committed. It sends it again under the same request id until a
    /// leader says so, as AWS's clients retry with a client token. Fails with [`Error::Busy`]
    /// while the agent's tenant has as much waiting as it may.
    pub fn send(&mut self, id: AgentId, event: &[u8]) -> Result<()> {
        let request = Request::Send {
            request: RequestId::random()?,
            agent: id,
            event: event.to_vec(),
        };
        match self.request(id, &request)? {
            Reply::Done => Ok(()),
            reply => Err(unexpected(&reply)),
        }
    }

    /// See [`Runtime::grant`](crate::Runtime::grant). Returns once the grant has committed. Fails
    /// if the cluster has no agent `target`.
    pub fn grant(&mut self, holder: AgentId, target: AgentId) -> Result<Handle> {
        match self.request(holder, &Request::Grant { holder, target })? {
            Reply::Granted(handle) => Ok(handle),
            reply => Err(unexpected(&reply)),
        }
    }

    /// Agent `id`'s state on its partition's leader, which may not have committed yet.
    pub fn state(&mut self, id: AgentId) -> Result<State> {
        match self.request(id, &Request::State(id))? {
            Reply::State(state) => Ok(state),
            reply => Err(unexpected(&reply)),
        }
    }

    /// The node that last answered for agent `id`'s partition, which led it then.
    pub fn leader(&self, id: AgentId) -> Option<u64> {
        let partition = Partition::of(id, self.cluster.depth);
        self.leaders.get(&partition).copied()
    }

    /// Fails with [`Error::NotServing`] if no leader answers in time, or [`Error::OutcomeUnknown`]
    /// if one may have taken a send without saying so.
    fn request(&mut self, agent: AgentId, request: &Request) -> Result<Reply> {
        let partition = Partition::of(agent, self.cluster.depth);
        let nodes: Vec<u64> = self.cluster.nodes.keys().copied().collect();
        let Some(&first) = nodes.first() else {
            return Err(Error::NotServing);
        };
        let next = |node| {
            let at = nodes.iter().position(|&each| each == node).unwrap_or(0);
            nodes[(at + 1) % nodes.len()]
        };
        let reads = matches!(request, Request::State(_));
        let sends = matches!(request, Request::Send { .. });
        let mut unsure = false;
        let frame = request.encode();
        let mut node = self.leader(agent).unwrap_or(first);
        for _ in 0..TRIES {
            let Some(address) = self.cluster.nodes.get(&node) else {
                node = first;
                continue;
            };
            // A connection for each request, so a node that is down refuses it before it is sent.
            let Ok(mut stream) = TcpStream::connect_timeout(address, CONNECT_TIMEOUT) else {
                node = next(node);
                thread::sleep(PAUSE);
                continue;
            };
            match exchange(&mut stream, &frame) {
                Ok(Reply::NotLeader(Some(leader))) if leader != node => node = leader,
                Ok(Reply::NotLeader(_)) => {
                    node = next(node);
                    thread::sleep(PAUSE);
                }
                Ok(Reply::Failed(message)) => return Err(Error::Refused(message)),
                Ok(Reply::Busy) => return Err(Error::Busy),
                Ok(Reply::Unknown) if sends => {
                    unsure = true;
                    node = next(node);
                    thread::sleep(PAUSE);
                }
                Ok(Reply::Unknown) => return Err(Error::OutcomeUnknown),
                Ok(reply) => {
                    self.leaders.insert(partition, node);
                    return Ok(reply);
                }
                Err(_) if reads || sends => {
                    unsure |= sends;
                    node = next(node);
                }
                Err(_) => return Err(Error::OutcomeUnknown),
            }
        }
        Err(if unsure {
            Error::OutcomeUnknown
        } else {
            Error::NotServing
        })
    }
}

fn exchange(stream: &mut TcpStream, frame: &[u8]) -> Result<Reply> {
    stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
    stream.set_nodelay(true)?;
    write_frame(stream, frame)?;
    Reply::decode(&read_frame(stream, MAX_FRAME)?)
}

fn unexpected(reply: &Reply) -> Error {
    Error::Corrupt(format!("reply: unexpected {reply:?}"))
}
