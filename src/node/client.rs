//! A client of a cluster: finds each partition's leader, and retries what is safe to repeat.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::thread;
use std::time::Duration;

use rustix::event::{self, PollFd, PollFlags, Timespec};
use rustls::{ClientConnection, StreamOwned};

use super::ClaimedCall;
use super::Cluster;
use super::auth::{Principal, Tls, require_loopback};
use super::connection::MAX_FRAME;
use super::wire::{Reply, Request};
use crate::agent::{AgentId, CallId, Handle, Response, State};
use crate::gateway::Preview;
use crate::partition::Partition;
use crate::record::{RequestId, read_frame, write_frame};
use crate::{Error, Result};

/// How long a client looks for a partition's leader, in tries a pause apart, before it gives up.
const TRIES: u32 = 200;
const PAUSE: Duration = Duration::from_millis(50);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(200);
/// How long a node may stay silent before the client tries the next. A slow one says that it is
/// there (see [`Reply::Pending`]). A limit on the wait for an answer would have clients send large
/// inputs again just when a disk has too much to do.
const SILENCE: Duration = Duration::from_secs(2);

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
    connections: BTreeMap<u64, Connection>,
    tls: Option<Tls>,
}

#[derive(Debug)]
enum Connection {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Connection {
    fn socket(&self) -> &TcpStream {
        match self {
            Self::Plain(stream) => stream,
            Self::Tls(stream) => &stream.sock,
        }
    }

    fn exchange(&mut self, frame: &[u8]) -> Result<Reply> {
        match self {
            Self::Plain(stream) => exchange(stream, frame),
            Self::Tls(stream) => exchange(stream, frame),
        }
    }
}

impl Client {
    /// Trust all processes on this host. Requests to external addresses are refused.
    pub fn new(cluster: Cluster) -> Self {
        Self {
            cluster,
            leaders: BTreeMap::new(),
            connections: BTreeMap::new(),
            tls: None,
        }
    }

    /// Authenticate as the client in `dir` and verify each node's certificate and identity.
    /// See `docs/transport.md` for the expected files.
    pub fn with_tls(cluster: Cluster, dir: &Path) -> Result<Self> {
        let tls = Tls::open(dir, &cluster.nodes, None)?;
        Ok(Self {
            tls: Some(tls),
            ..Self::new(cluster)
        })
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
        match self.request_of(id, &request)? {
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
        match self.request_of(holder, &grant)? {
            Reply::Granted(handle) => Ok(handle),
            reply => Err(unexpected(&reply)),
        }
    }

    /// Agent `id`'s committed state after the leader has confirmed its authority with a quorum.
    /// A committed input may still be waiting for its agent to run.
    pub fn state(&mut self, id: AgentId) -> Result<State> {
        match self.request_of(id, &Request::State(id))? {
            Reply::State(state) => Ok(state),
            reply => Err(unexpected(&reply)),
        }
    }

    /// What has come so far of the reply that agent `id` waits for, from byte `from` of `stream` on:
    /// ask from 0 of 0 first, and then from the end of the last answer. The bytes are the
    /// provider's own. Expect gaps, as only the latest 64 KiB are kept, and another `stream` when
    /// the reply starts over, which makes what came before void.
    ///
    /// `None` if nothing has come, which is always so for an endpoint that doesn't stream (see
    /// [`Gateways::add_endpoints`](crate::Gateways::add_endpoints)) and once the reply is whole.
    /// Its end may never show here, and the agent may yet do something else with it, so take the
    /// answer from [`Client::state`].
    pub fn preview(&mut self, id: AgentId, stream: u64, from: u64) -> Result<Option<Preview>> {
        let request = Request::Preview {
            agent: id,
            stream,
            from,
        };
        match self.request_of(id, &request)? {
            Reply::Preview(preview) => Ok(preview),
            reply => Err(unexpected(&reply)),
        }
    }

    /// The calls to once endpoints (see
    /// [`Gateways::add_once_endpoints`](crate::Gateways::add_once_endpoints)) that have no answer
    /// yet, by partition and agent. Only an operator may ask, and gets their tenant's.
    pub fn calls(&mut self) -> Result<Vec<ClaimedCall>> {
        let mut calls = Vec::new();
        for partition in Partition::all(self.cluster.depth) {
            let mut next = Some(AgentId(0));
            while let Some(from) = next {
                let request = Request::Calls {
                    partition,
                    from,
                    tenant: None,
                };
                let page = match self.request(partition, &request)? {
                    Reply::Calls(page) => page,
                    reply => return Err(unexpected(&reply)),
                };
                let last = page.last().map(|last| last.call.agent.0);
                next = last.and_then(|last| last.checked_add(1)).map(AgentId);
                calls.extend(page);
            }
        }
        Ok(calls)
    }

    /// Gives agent `id` what became of its `call`, which must be held (see [`ClaimedCall`]): what
    /// the provider answered, or why it did not act, in at most 1 KiB. Only an operator may, once
    /// they have checked with the provider, and the journal keeps their id with it. Returns once it
    /// has committed. After [`Error::OutcomeUnknown`], look at [`Client::calls`] again.
    pub fn settle(&mut self, id: AgentId, call: CallId, response: Response) -> Result<()> {
        let request = Request::Settle {
            agent: id,
            call,
            response,
            by: None,
        };
        match self.request_of(id, &request)? {
            Reply::Done => Ok(()),
            reply => Err(unexpected(&reply)),
        }
    }

    /// The node that last answered for agent `id`'s partition, which led it then.
    pub fn leader(&self, id: AgentId) -> Option<u64> {
        let partition = Partition::of(id, self.cluster.depth);
        self.leaders.get(&partition).copied()
    }

    /// Asks the leader of `agent`'s partition (see [`Client::request`]).
    fn request_of(&mut self, agent: AgentId, request: &Request) -> Result<Reply> {
        self.request(Partition::of(agent, self.cluster.depth), request)
    }

    /// Fails with [`Error::NotServing`] if no leader answers in time, or [`Error::OutcomeUnknown`]
    /// if one may have taken a write without saying so.
    #[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
    fn request(&mut self, partition: Partition, request: &Request) -> Result<Reply> {
        if self.tls.is_none() {
            require_loopback(&self.cluster.nodes)?;
        }
        let nodes: Vec<u64> = self.cluster.nodes.keys().copied().collect();
        let Some(&first) = nodes.first() else {
            return Err(Error::NotServing);
        };
        let next = |node| {
            let at = nodes.iter().position(|&each| each == node).unwrap_or(0);
            nodes[(at + 1) % nodes.len()]
        };
        let reads = matches!(
            request,
            Request::State(_) | Request::Preview { .. } | Request::Calls { .. }
        );
        let keyed = matches!(request, Request::Send { .. } | Request::GrantOnce { .. });
        let mut unsure = false;
        let frame = request.encode();
        let mut node = self.leaders.get(&partition).copied().unwrap_or(first);
        for _ in 0..TRIES {
            if !self.cluster.nodes.contains_key(&node) {
                node = first;
                continue;
            }
            let stream = match self.connect(node) {
                Ok(Some(stream)) => stream,
                Ok(None) => {
                    node = next(node);
                    thread::sleep(PAUSE);
                    continue;
                }
                Err(_) if unsure => return Err(Error::OutcomeUnknown),
                Err(err) => return Err(err),
            };
            let reply = stream.exchange(&frame);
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
    fn connect(&mut self, node: u64) -> Result<Option<&mut Connection>> {
        // A node that stopped has closed its end, and a request sent on it would be lost, so a
        // node that is down refuses a request before it is sent.
        if self
            .connections
            .get(&node)
            .is_some_and(|stream| !is_open(stream.socket()))
        {
            self.connections.remove(&node);
        }
        match self.connections.entry(node) {
            Entry::Occupied(entry) => Ok(Some(entry.into_mut())),
            Entry::Vacant(entry) => {
                let address = self
                    .cluster
                    .nodes
                    .get(&node)
                    .ok_or(Error::NotMember(node))?;
                let Ok(mut stream) = TcpStream::connect_timeout(address, CONNECT_TIMEOUT) else {
                    return Ok(None);
                };
                stream.set_read_timeout(Some(SILENCE))?;
                stream.set_write_timeout(Some(SILENCE))?;
                stream.set_nodelay(true)?;
                let connection = if let Some(tls) = &self.tls {
                    let mut session = tls.connect(node)?;
                    while session.is_handshaking() {
                        if let Err(err) = session.complete_io(&mut stream) {
                            if err.kind() == io::ErrorKind::InvalidData {
                                return Err(Error::Refused("TLS authentication failed".into()));
                            }
                            return Ok(None);
                        }
                    }
                    if tls.identify(session.peer_certificates()) != Some(Principal::Peer(node)) {
                        return Err(Error::Refused("unexpected TLS node identity".into()));
                    }
                    Connection::Tls(Box::new(StreamOwned::new(session, stream)))
                } else {
                    Connection::Plain(stream)
                };
                Ok(Some(entry.insert(connection)))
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

fn exchange(stream: &mut (impl Read + Write), frame: &[u8]) -> Result<Reply> {
    write_frame(stream, frame)?;
    loop {
        match Reply::decode(&read_frame(stream, MAX_FRAME)?)? {
            Reply::Pending => {}
            reply => return Ok(reply),
        }
    }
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

    /// Two nodes, of which the client asks the first one first.
    fn pair() -> ([TcpListener; 2], Client) {
        let nodes = [(); 2].map(|()| TcpListener::bind("127.0.0.1:0").unwrap());
        let addresses = nodes.each_ref().map(|node| node.local_addr().unwrap());
        let cluster = Cluster {
            nodes: (1..).zip(addresses).collect(),
            depth: 0,
        };
        (nodes, Client::new(cluster))
    }

    #[test]
    fn a_client_leaves_a_node_that_goes_silent() {
        let ([silent, other], mut client) = pair();
        let nodes = thread::spawn(move || {
            let mut unanswered = silent.accept().unwrap().0;
            let sent = read_frame(&mut unanswered, MAX_FRAME).unwrap();
            let mut stream = other.accept().unwrap().0;
            assert_eq!(read_frame(&mut stream, MAX_FRAME).unwrap(), sent);
            write_frame(&mut stream, &Reply::Done.encode()).unwrap();
        });
        let start = Instant::now();
        client.send(AgentId(1), b"event").unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
        nodes.join().unwrap();
    }

    #[test]
    fn a_client_sends_once_to_a_node_that_is_slow_but_says_so() {
        let ([slow, other], mut client) = pair();
        let nodes = thread::spawn(move || {
            let mut stream = slow.accept().unwrap().0;
            read_frame(&mut stream, MAX_FRAME).unwrap();
            let start = Instant::now();
            while start.elapsed() < SILENCE + Duration::from_millis(500) {
                write_frame(&mut stream, &Reply::Pending.encode()).unwrap();
                thread::sleep(Duration::from_millis(500));
            }
            write_frame(&mut stream, &Reply::Done.encode()).unwrap();
            // Once the client hangs up, it has sent nothing else to either node.
            assert!(read_frame(&mut stream, MAX_FRAME).is_err());
            for node in [slow, other] {
                node.set_nonblocking(true).unwrap();
                assert!(node.accept().is_err());
            }
        });
        client.send(AgentId(1), b"event").unwrap();
        drop(client);
        nodes.join().unwrap();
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
