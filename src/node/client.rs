use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::net::TcpStream;
use std::thread;
use std::time::Duration;

use rustix::event::{self, PollFd, PollFlags, Timespec};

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
/// Retries reads and keyed requests on connection loss. The caller can supply the same request
/// id after a restart via [`Client::send_once`] and [`Client::grant_once`].
#[derive(Debug)]
pub struct Client {
    cluster: Cluster,
    leaders: BTreeMap<Partition, u64>,
    /// A connection to each node asked, kept open between requests, as HTTP keeps connections
    /// alive. One that failed is closed, so none has a reply waiting.
    connections: BTreeMap<u64, TcpStream>,
}

impl Client {
    pub fn new(cluster: Cluster) -> Self {
        Self {
            cluster,
            leaders: BTreeMap::new(),
            connections: BTreeMap::new(),
        }
    }

    /// Queues `event` for agent `id` once (see [`Runtime::send_once`](crate::Runtime::send_once)),
    /// returning once it has committed. It sends it again under the same request id until a
    /// leader says so, as AWS's clients retry with a client token. Fails with [`Error::Busy`]
    /// while the agent's tenant has as much waiting as it may.
    pub fn send(&mut self, id: AgentId, event: &[u8]) -> Result<()> {
        self.send_once(RequestId::random()?, id, event)
    }

    /// Like [`Client::send`], with a caller-supplied id that survives a client restart. Reuse
    /// it only for the same event and agent, within [`Runtime::send_once`](crate::Runtime::send_once)'s
    /// retry window.
    pub fn send_once(&mut self, request: RequestId, id: AgentId, event: &[u8]) -> Result<()> {
        let request = Request::Send {
            request,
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
        self.grant_once(RequestId::random()?, holder, target)
    }

    /// Repeating the grant with the same request id returns its original handle within the
    /// partition's retry window.
    pub fn grant_once(
        &mut self,
        request: RequestId,
        holder: AgentId,
        target: AgentId,
    ) -> Result<Handle> {
        let grant = Request::GrantOnce {
            request,
            holder,
            target,
        };
        match self.request(holder, &grant)? {
            Reply::Granted(handle) => Ok(handle),
            reply => Err(unexpected(&reply)),
        }
    }

    /// Agent `id`'s committed state after the leader has confirmed its authority with a quorum.
    /// A committed input may still be waiting for its agent to run.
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
    /// if one may have taken a write without saying so.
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
        let keyed = matches!(request, Request::Send { .. } | Request::GrantOnce { .. });
        let mut unsure = false;
        let frame = request.encode();
        let mut node = self.leader(agent).unwrap_or(first);
        for _ in 0..TRIES {
            if !self.cluster.nodes.contains_key(&node) {
                node = first;
                continue;
            }
            let Some(stream) = self.connect(node) else {
                node = next(node);
                thread::sleep(PAUSE);
                continue;
            };
            let reply = exchange(stream, &frame);
            if reply.is_err() {
                self.connections.remove(&node);
            }
            match reply {
                Ok(Reply::NotLeader(Some(leader))) if leader != node => node = leader,
                Ok(Reply::NotLeader(_)) => {
                    node = next(node);
                    thread::sleep(PAUSE);
                }
                Ok(Reply::Failed(message)) => return Err(Error::Refused(message)),
                Ok(Reply::Busy) => return Err(Error::Busy),
                Ok(Reply::Unknown) if keyed => {
                    unsure = true;
                    node = next(node);
                    thread::sleep(PAUSE);
                }
                Ok(Reply::Unknown) => return Err(Error::OutcomeUnknown),
                Ok(reply) => {
                    self.leaders.insert(partition, node);
                    return Ok(reply);
                }
                Err(_) if reads || keyed => {
                    unsure |= keyed;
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

    /// The connection to `node`, opened if there is none. `None` if `node` can't be reached.
    fn connect(&mut self, node: u64) -> Option<&mut TcpStream> {
        // A node that stopped has closed its end, and a request sent on it would be lost, so a
        // node that is down refuses a request before it is sent.
        if self
            .connections
            .get(&node)
            .is_some_and(|stream| !is_open(stream))
        {
            self.connections.remove(&node);
        }
        match self.connections.entry(node) {
            Entry::Occupied(entry) => Some(entry.into_mut()),
            Entry::Vacant(entry) => {
                let address = self.cluster.nodes.get(&node)?;
                let stream = TcpStream::connect_timeout(address, CONNECT_TIMEOUT).ok()?;
                stream.set_read_timeout(Some(REPLY_TIMEOUT)).ok()?;
                stream.set_write_timeout(Some(REPLY_TIMEOUT)).ok()?;
                stream.set_nodelay(true).ok()?;
                Some(entry.insert(stream))
            }
        }
    }
}

/// Whether the other end still holds `stream` open. It has no reply waiting, so anything to read
/// means it closed.
fn is_open(stream: &TcpStream) -> bool {
    let mut fds = [PollFd::new(stream, PollFlags::IN)];
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    matches!(event::poll(&mut fds, Some(&now)), Ok(0))
}

fn exchange(stream: &mut TcpStream, frame: &[u8]) -> Result<Reply> {
    write_frame(stream, frame)?;
    Reply::decode(&read_frame(stream, MAX_FRAME)?)
}

fn unexpected(reply: &Reply) -> Error {
    Error::Corrupt(format!("reply: unexpected {reply:?}"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::net::TcpListener;
    use std::time::Instant;

    use super::*;
    use crate::agent::AgentId;
    use crate::record::{read_frame, write_frame};

    fn listen() -> (TcpListener, Client) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let cluster = Cluster {
            nodes: BTreeMap::from([(1, listener.local_addr().unwrap())]),
            depth: 0,
        };
        (listener, Client::new(cluster))
    }

    /// Answers each request on `stream` with an empty state, until it closes.
    fn answer(mut stream: TcpStream) {
        while let Ok(frame) = read_frame(&mut stream, MAX_FRAME) {
            Request::decode(&frame).unwrap();
            write_frame(&mut stream, &Reply::State(State::new()).encode()).unwrap();
        }
    }

    #[test]
    fn a_client_sends_its_requests_on_one_connection() {
        let (listener, mut client) = listen();
        let node = thread::spawn(move || {
            answer(listener.accept().unwrap().0);
            // Once the client hangs up, nothing else connected.
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err());
        });
        for _ in 0..3 {
            client.state(AgentId(1)).unwrap();
        }
        drop(client);
        node.join().unwrap();
    }

    #[test]
    fn a_connection_the_other_end_closed_is_not_open() {
        let (listener, _) = listen();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        assert!(is_open(&stream));
        drop(accepted);
        let deadline = Instant::now() + Duration::from_secs(5);
        while is_open(&stream) {
            assert!(Instant::now() < deadline, "the close never showed");
        }
    }
}
