//! One thread drives Raft and TCP, and a writer persists one shared batch at a time.
//! The event loop polls its sockets, the writer and its workers' pipes until
//! the next tick, hands the node what arrives, starts its agents' steps and makes their calls, and
//! sends what it produces, framed as in `record`. External addresses require mutual TLS.
//! Plaintext mode trusts every local caller, including peers.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use raft::eraftpb::MessageType;
use rustix::event::{self, PollFd, PollFlags, Timespec};
use rustix::io::Errno;

use super::Node;
use super::auth::{Channel, Principal, Tls, require_loopback};
use super::buffer::{Buffer, Pool};
use super::transfer::{self, Incoming, Outgoing};
use super::wire::{Reply, Request};
use super::writer::Writer;
use crate::gateway::Gateways;
use crate::journal::{Journal, JournalSample};
use crate::worker::Workers;
use crate::{AgentId, Call, CallId, Error, Result};

/// etcd's heartbeat interval, so a leader that goes quiet is replaced in one to two seconds.
const TICK: Duration = Duration::from_millis(100);
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_millis(200);
/// How long to wait before connecting again to a peer that refused.
const RECONNECT: Duration = Duration::from_secs(1);
/// Bounds what a peer or client can make a node allocate.
pub(super) const MAX_FRAME: u64 = 64 << 20;
/// A connection with more than this waiting to be sent is given up on.
const MAX_UNSENT: usize = (64 << 20) + 8;
/// Return to Raft and the workers even if one peer can keep the socket readable.
const READ_BUDGET: usize = 256 << 10;
const READ_SIZE: usize = 64 << 10;
const ACCEPT_BUDGET: usize = 32;
const MAX_CONNECTIONS: usize = 1_024;

impl Node {
    /// For trusted loopback development only. Use [`Node::serve_tls`] on shared hosts.
    /// Listens at this node's address and serves until a partition fails, which stops the node
    /// (see [`Error::Stopped`]), or a worker or gateway doesn't start. Agents run in `worker`, the
    /// `colossal-worker` program, and their calls go to `gateways`, both beside the node's loop.
    pub fn serve(&mut self, worker: &Path, gateways: Gateways) -> Result<()> {
        require_loopback(&self.cluster.nodes)?;
        self.listen(worker, gateways, None)
    }

    /// Serve only authenticated, authorized TLS connections. See `docs/transport.md`
    /// for the certificate directory and tenant mapping.
    pub fn serve_tls(&mut self, worker: &Path, gateways: Gateways, dir: &Path) -> Result<()> {
        let tls = Tls::open(dir, &self.cluster.nodes, Some(self.id))?;
        self.listen(worker, gateways, Some(tls))
    }

    fn listen(&mut self, worker: &Path, gateways: Gateways, tls: Option<Tls>) -> Result<()> {
        self.check_running()?;
        let server = Server::bind(self.id, &self.cluster.nodes, tls)?;
        let result = Writer::run(Journal::sync, |writer| {
            self.run_server(server, worker, gateways, writer)
        });
        // Losing the worker pool can strand jobs already handed to it.
        self.stopped = true;
        result
    }

    fn run_server(
        &mut self,
        mut server: Server,
        worker: &Path,
        mut gateways: Gateways,
        writer: &Writer,
    ) -> Result<()> {
        for runtime in self.partitions.values_mut() {
            runtime.stream_snapshots();
        }
        let mut workers = Workers::new(worker);
        let mut dispatch = Dispatch::default();
        let sample_queues = std::env::var("COLOSSAL_QUEUE_SAMPLES").as_deref() == Ok("1");
        let sample_syncs = std::env::var("COLOSSAL_SYNC_SAMPLES").as_deref() == Ok("1");
        if sample_syncs {
            self.timing = Some(Box::default());
            self.journal.as_mut().ok_or(Error::Stopped)?.sample = Some(JournalSample::default());
        }
        let mut report_syncs = false;
        let mut next = Instant::now() + TICK;
        loop {
            let deadlines = [workers.deadline(), gateways.deadline()];
            let deadline = deadlines.into_iter().flatten().fold(next, Instant::min);
            let previous = self.tokens;
            server.wait(
                workers
                    .poll_fds()
                    .chain(gateways.poll_fds())
                    .chain(self.journal.is_none().then(|| writer.poll_fd())),
                deadline,
            )?;
            dispatch.enqueue(self.complete_sync(writer)?);
            server.receive(self)?;
            // A quorum reply can commit an already durable input. Flush its
            // receipt before the next batch can block on a different disk sync.
            self.collect_receipts();
            if !self.replies.is_empty() {
                server.send_replies(self.replies.drain(..));
            }
            workers.pump()?;
            let until = Instant::now() + Duration::from_micros(500);
            workers.dispatch_warm(until)?;
            gateways.pump();
            if Instant::now() >= next {
                next += TICK;
                self.tick()?;
                if self.ticks.is_multiple_of(10) {
                    // Trial diagnostics must not turn a full log disk into a node error.
                    if sample_queues {
                        let _ = self.write_queues(&mut io::stderr().lock());
                    }
                    report_syncs = sample_syncs;
                }
            }
            if report_syncs && self.journal.is_some() {
                let _ = self.write_syncs(&mut io::stderr().lock());
                report_syncs = false;
            }
            for answer in workers.take_answers() {
                self.finish(answer);
            }
            for (call, result) in gateways.take_results() {
                match result {
                    Ok(result) => dispatch.results.push_back((call, result)),
                    Err(Error::CallFailed(reason)) => self.pause_call(&call, &reason)?,
                    Err(err) => return Err(err),
                }
            }
            dispatch.resume(self)?;
            self.fill_batch(&mut workers, until, previous)?;
            if self.journal.is_some() {
                dispatch.enqueue(self.start_sync(writer, &mut server)?);
            }
            server.send(self)?;
            dispatch.start(self, &mut gateways)?;
            workers.dispatch()?;
            for job in self.take_up_to(workers.capacity())? {
                workers.start(job)?;
            }
        }
    }

    fn start_sync(&mut self, writer: &Writer, server: &mut Server) -> Result<Vec<Call>> {
        self.check_running()?;
        self.stopped = true;
        let calls = self.prepare_batch(|peer, request| {
            // Never wait for a connect before submitting our own journal.
            let Some(connection) = server.peers.get_mut(&peer) else {
                return false;
            };
            connection.send(&request.encode());
            if !connection.flush() {
                server.peers.remove(&peer);
            }
            true
        })?;
        let batch = self.take_batch();
        if !batch.writes.is_empty() {
            server.read_ahead.fill(0);
            if let Some(timing) = &mut self.timing {
                timing.submit();
            }
            writer.submit(self.journal.take().ok_or(Error::Stopped)?, batch)?;
        }
        self.stopped = false;
        Ok(calls)
    }

    fn complete_sync(&mut self, writer: &Writer) -> Result<Vec<Call>> {
        self.check_running()?;
        if self.journal.is_some() {
            return Ok(Vec::new());
        }
        self.stopped = true;
        let completion = writer.completion()?;
        if let Some(timing) = &mut self.timing {
            timing.poll(completion.is_some());
        }
        let calls = if let Some((journal, result)) = completion {
            self.journal = Some(journal);
            self.persisted(result?)?
        } else {
            Vec::new()
        };
        self.stopped = false;
        Ok(calls)
    }

    /// Fast steps can join this batch without waiting for another disk sync.
    /// Bound the time spent filling a batch even if a worker is slow.
    fn fill_batch(&mut self, workers: &mut Workers, until: Instant, previous: u64) -> Result<()> {
        for pass in 0..8 {
            if Instant::now() >= until {
                break;
            }
            let jobs = self.take_up_to(workers.capacity())?;
            let lone_input = self.journal.is_some()
                && pass == 0
                && matches!(jobs.as_slice(), [job] if job.result.is_none()
                    && self.lone_input_since(previous) == Some(job.agent));
            for job in jobs {
                workers.enqueue(job)?;
                workers.dispatch_warm(until)?;
            }
            if lone_input {
                workers.poll_lone_step(until)?;
            }
            workers.pump()?;
            workers.dispatch_warm(until)?;
            let answers = workers.take_answers();
            if answers.is_empty() {
                break;
            }
            for answer in answers {
                self.finish(answer);
            }
        }
        Ok(())
    }

    fn write_syncs(&mut self, out: &mut impl Write) -> io::Result<()> {
        let Some(sample) = self
            .journal
            .as_mut()
            .and_then(|journal| journal.sample.as_mut())
        else {
            return Ok(());
        };
        let sample = std::mem::take(sample);
        let mut out = io::BufWriter::new(out);
        let now = std::time::SystemTime::UNIX_EPOCH
            .elapsed()
            .map_err(io::Error::other)?;
        writeln!(
            out,
            "journal unix_ms={} node={} bytes={} appends={} append_us={} compactions={} syncs={} sync_us={} max_sync_us={} rewrites={}",
            now.as_millis(),
            self.id,
            sample.bytes,
            sample.appends,
            sample.append.as_micros(),
            sample.compactions,
            sample.syncs,
            sample.sync.as_micros(),
            sample.longest.as_micros(),
            sample.rewrites
        )?;
        if let Some(timing) = &mut self.timing {
            timing.write(&mut out, now.as_millis(), self.id)?;
        }
        out.flush()
    }

    fn write_queues(&self, out: &mut impl Write) -> io::Result<()> {
        // Keep each sample together when several nodes share the same log.
        let mut out = io::BufWriter::new(out);
        let now = std::time::SystemTime::UNIX_EPOCH
            .elapsed()
            .map_err(io::Error::other)?;
        for (partition, runtime) in &self.partitions {
            writeln!(
                out,
                "queue unix_ms={} node={} partition={} serving={} bytes={}",
                now.as_millis(),
                self.id,
                partition.prefix,
                runtime.is_serving(),
                runtime.queued()
            )?;
        }
        out.flush()
    }

    fn pause_call(&mut self, call: &Call, reason: &str) -> Result<()> {
        match self.runtime(call.agent).mark_uncertain(call) {
            Ok(()) => eprintln!(
                "node {}: reconcile agent {} call {}: {reason}",
                self.id, call.agent, call.id
            ),
            Err(Error::NotServing | Error::NotWaiting { .. }) => {}
            Err(err) => return Err(err),
        }
        Ok(())
    }
}

/// Hold one committed ID per waiting agent. The request bytes stay in the invocation until
/// the gateway has space. Recheck ownership and ID since a leader may change while queued.
#[derive(Default)]
struct Dispatch {
    queue: VecDeque<AgentId>,
    ids: BTreeMap<AgentId, CallId>,
    results: VecDeque<(Call, Vec<u8>)>,
}

impl Dispatch {
    fn enqueue(&mut self, calls: Vec<Call>) {
        for call in calls {
            if self.ids.insert(call.agent, call.id).is_none() {
                self.queue.push_back(call.agent);
            }
        }
    }

    /// A completed provider call must never be issued again just because its partition
    /// is full. Keep its result until that partition makes room.
    fn resume(&mut self, node: &mut Node) -> Result<()> {
        for _ in 0..self.results.len() {
            let (call, result) = self.results.pop_front().expect("one turn per result");
            match node.resume(&call, &result) {
                Ok(()) => {}
                Err(Error::Busy) => self.results.push_back((call, result)),
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    fn start(&mut self, node: &mut Node, gateways: &mut Gateways) -> Result<()> {
        use std::collections::BTreeSet;

        use crate::Partition;

        // A retained result still owns one gateway slot and both bodies.
        // Skip only the partitions that have not consumed their results yet.
        let depth = node.cluster.depth;
        let mut paused = BTreeSet::new();
        let mut requests = 0;
        let mut replies = 0;
        for (call, reply) in &self.results {
            paused.insert(Partition::of(call.agent, depth));
            requests += call.request.len();
            replies += reply.len();
        }
        gateways.dispatch(replies)?;
        for _ in 0..self.queue.len() {
            if gateways.capacity() <= self.results.len() {
                break;
            }
            let id = self.queue[0];
            // A checkpoint defers this group's Raft messages, including
            // higher terms. Recheck the call after applying those messages.
            if paused.contains(&Partition::of(id, depth)) || node.runtime(id).store().is_none() {
                self.queue.rotate_left(1);
                continue;
            }
            if let Some(call) = node.runtime(id).releasable(id)
                && call.id == self.ids[&id]
            {
                match gateways.start_reserving(call, requests, replies) {
                    Ok(()) => {}
                    Err(Error::Busy) => {
                        self.queue.rotate_left(1);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            self.ids.remove(&id);
            self.queue.pop_front();
        }
        Ok(())
    }
}

struct Server {
    /// Raft frame bytes accepted per group while the previous batch syncs.
    read_ahead: [usize; 1 << super::MAX_DEPTH],
    incoming: Incoming,
    outgoing: Option<Outgoing>,
    tls: Option<Rc<Tls>>,
    input: Pool,
    output: Pool,
    nodes: BTreeMap<u64, SocketAddr>,
    listener: TcpListener,
    /// Connections from peers and clients, by a number of our own.
    accepted: BTreeMap<u64, Connection>,
    connections: u64,
    /// Connections to peers, opened when there is something to send.
    peers: BTreeMap<u64, Connection>,
    refused: BTreeMap<u64, Instant>,
    /// What one read takes from a socket, shared so that a quiet connection costs nothing.
    scratch: Box<[u8]>,
}

struct Connection {
    tls: Option<Box<Channel>>,
    stream: TcpStream,
    received: Buffer,
    unsent: Buffer,
    write_budget: usize,
    overflow: bool,
    /// Whether to read this turn: the socket is ready, or the last read stopped early.
    readable: bool,
}

impl Server {
    fn bind(id: u64, nodes: &BTreeMap<u64, SocketAddr>, tls: Option<Tls>) -> Result<Self> {
        let address = nodes.get(&id).ok_or(Error::NotMember(id))?;
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            read_ahead: [0; 1 << super::MAX_DEPTH],
            incoming: Incoming::default(),
            outgoing: None,
            tls: tls.map(Rc::new),
            input: Pool::new(),
            output: Pool::new(),
            nodes: nodes.clone(),
            listener,
            accepted: BTreeMap::new(),
            connections: 0,
            peers: BTreeMap::new(),
            refused: BTreeMap::new(),
            scratch: vec![0; READ_SIZE].into(),
        })
    }

    fn accept(&mut self) {
        for _ in 0..ACCEPT_BUDGET {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if self.accepted.len() < MAX_CONNECTIONS
                        && let Ok(connection) = Connection::new(stream, self, None)
                    {
                        self.connections += 1;
                        self.accepted.insert(self.connections, connection);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                // Out of descriptors, say: the peer will try again.
                Err(_) => break,
            }
        }
    }

    /// Give disk errors priority over new admissions after the poll.
    fn wait<'a>(
        &mut self,
        pipes: impl Iterator<Item = PollFd<'a>>,
        deadline: Instant,
    ) -> Result<()> {
        let can_send = self.outgoing.as_ref().is_some_and(|transfer| {
            self.peers
                .get(&transfer.peer)
                .is_some_and(|connection| connection.unsent.bytes().is_empty())
        });
        let connections = || self.accepted.values().chain(self.peers.values());
        let left = if can_send || connections().any(|connection| connection.readable) {
            Duration::ZERO
        } else {
            deadline.saturating_duration_since(Instant::now())
        };
        let left = Timespec::try_from(left).map_err(io::Error::other)?;
        let mut fds: Vec<_> = pipes.collect();
        fds.push(PollFd::new(&self.listener, PollFlags::IN));
        let first = fds.len();
        for connection in connections() {
            let mut ready = PollFlags::IN;
            if connection.wants_write() {
                ready |= PollFlags::OUT;
            }
            fds.push(PollFd::new(&connection.stream, ready));
        }
        match event::poll(&mut fds, Some(&left)) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(err) => return Err(io::Error::from(err).into()),
        }
        let ready: Vec<bool> = fds[first..]
            .iter()
            .map(|fd| !fd.revents().is_empty())
            .collect();
        let connections = self.accepted.values_mut().chain(self.peers.values_mut());
        for (connection, ready) in connections.zip(ready) {
            connection.readable |= ready;
            connection.write_budget = READ_BUDGET;
        }
        Ok(())
    }

    fn receive(&mut self, node: &mut Node) -> Result<()> {
        self.accept();
        self.incoming.expire();
        let ready: Vec<u64> = self
            .accepted
            .iter()
            .filter(|(_, connection)| connection.wants_read())
            .map(|(&id, _)| id)
            .collect();
        for id in ready {
            let connection = self.accepted.get_mut(&id).expect("listed above");
            let mut open = connection.receive(&mut self.scratch);
            for frame in connection.frames() {
                let Some(frame) = frame else {
                    open = false;
                    break;
                };
                if !connection.can_receive_snapshot() && !Request::client_frame(&frame) {
                    open = false;
                    break;
                }
                if frame.first() == Some(&transfer::BLOCK) {
                    let sender = connection.tls.as_ref().and_then(|tls| tls.principal());
                    match self.incoming.receive(id, &frame, node, sender) {
                        Ok(Some((partition, message, stage))) => {
                            let runtime = node
                                .partitions
                                .get_mut(&partition)
                                .expect("checked at start");
                            runtime.receive_staged(message, stage)?;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            eprintln!("snapshot transfer dropped: {err}");
                            open = false;
                            break;
                        }
                    }
                } else {
                    let Ok(request) = Request::decode(&frame) else {
                        open = false;
                        break;
                    };
                    // TCP snapshots must pass through the verified store installer.
                    if matches!(&request, Request::Raft(_, m) if m.msg_type() == MessageType::MsgSnapshot || m.snapshot.is_some())
                    {
                        open = false;
                        break;
                    }
                    // Multiplexed peers can be carrying heartbeats for healthy groups.
                    // Limit each follower to one read budget (plus a final whole frame)
                    // behind the writer. Raft retries excess messages on its own.
                    if node.journal.is_none()
                        && let Request::Raft(group, message) = &request
                        && let Some(runtime) = node.partitions.get(group)
                        && (runtime.store().is_none() || !runtime.leads(message.term))
                    {
                        let index = usize::try_from(group.prefix).expect("local partition");
                        let bytes = &mut self.read_ahead[index];
                        if *bytes >= READ_BUDGET {
                            continue;
                        }
                        *bytes += frame.len();
                    }
                    connection.dispatch(id, node, request)?;
                }
            }
            if !open {
                self.accepted.remove(&id);
                self.incoming.close(id);
            }
        }
        // Peers never answer on our connections, so reading only tells when one closes.
        self.peers.retain(|_, connection| {
            let open = !connection.wants_read() || connection.receive(&mut self.scratch);
            connection
                .received
                .consume(connection.received.bytes().len());
            open
        });
        Ok(())
    }

    /// Sends what `node` has produced, and as much as the network takes now.
    fn send(&mut self, node: &mut Node) -> Result<()> {
        // A continuation on a replacement connection cannot complete an old image.
        // Drop a stalled socket too, so the receiver discards its prefix immediately.
        if let Some(old) = self.outgoing.take_if(|transfer| {
            transfer.expired()
                || !self.peers.contains_key(&transfer.peer)
                || !node.partitions[&transfer.partition].leads(transfer.term)
        }) {
            self.peers.remove(&old.peer);
            node.partitions
                .get_mut(&old.partition)
                .expect("local group")
                .snapshot_sent(old.peer, old.term, false);
        }
        for (peer, request) in node.take_messages() {
            self.connect(peer);
            match request {
                Request::Raft(partition, message)
                    if message.msg_type() == MessageType::MsgSnapshot =>
                {
                    let runtime = node.partitions.get_mut(&partition).expect("local group");
                    if self.outgoing.is_none()
                        && self.peers.contains_key(&peer)
                        && runtime.leads(message.term)
                        && let Some(store) = runtime.store_mut()
                    {
                        let rows = store.rows()?;
                        self.outgoing = Some(Outgoing::start(partition, message, rows)?);
                    } else {
                        runtime.snapshot_sent(peer, message.term, false);
                    }
                }
                request => {
                    if let Some(connection) = self.peers.get_mut(&peer) {
                        connection.send(&request.encode());
                    }
                }
            }
        }
        self.send_block(node)?;
        self.send_replies(node.take_replies());
        self.peers.retain(|_, connection| connection.flush());
        Ok(())
    }

    fn send_replies(&mut self, replies: impl IntoIterator<Item = (u64, Reply)>) {
        for (connection, reply) in replies {
            if let Some(connection) = self.accepted.get_mut(&connection) {
                connection.send(&reply.encode());
            }
        }
        self.accepted.retain(|id, connection| {
            let open = connection.flush();
            if !open {
                self.incoming.close(*id);
            }
            open
        });
    }

    /// Send at most one block per turn. Heartbeats and append responses take priority.
    fn send_block(&mut self, node: &mut Node) -> Result<()> {
        let Some(transfer) = &mut self.outgoing else {
            return Ok(());
        };
        let connection = self.peers.get_mut(&transfer.peer).expect("checked above");
        if connection.unsent.bytes().len() < transfer::CHUNK {
            let (block, done) = transfer.next()?;
            connection.send(&block);
            if done {
                node.partitions
                    .get_mut(&transfer.partition)
                    .expect("local group")
                    .snapshot_sent(transfer.peer, transfer.term, true);
                self.outgoing = None;
            }
        }
        Ok(())
    }

    fn connect(&mut self, peer: u64) {
        if self.peers.contains_key(&peer)
            || self
                .refused
                .get(&peer)
                .is_some_and(|at| at.elapsed() < RECONNECT)
        {
            return;
        }
        let Some(address) = self.nodes.get(&peer) else {
            return;
        };
        let connected = TcpStream::connect_timeout(address, CONNECT_TIMEOUT)
            .and_then(|stream| Connection::new(stream, self, Some(peer)));
        let Ok(connection) = connected else {
            self.refused.insert(peer, Instant::now());
            return;
        };
        self.peers.insert(peer, connection);
    }
}

impl Connection {
    fn new(stream: TcpStream, server: &Server, peer: Option<u64>) -> io::Result<Self> {
        let tls = server
            .tls
            .as_ref()
            .map(|tls| Channel::new(tls, peer))
            .transpose()?;
        Self::open(stream, &server.input, &server.output, tls)
    }

    fn open(
        stream: TcpStream,
        input: &Pool,
        output: &Pool,
        tls: Option<Channel>,
    ) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream,
            tls: tls.map(Box::new),
            received: input.buffer(),
            unsent: output.buffer(),
            write_budget: READ_BUDGET,
            overflow: false,
            readable: true,
        })
    }

    /// A handshake is read every turn, so that one that stalls times out.
    fn wants_read(&self) -> bool {
        self.readable
            || self
                .tls
                .as_ref()
                .is_some_and(|tls| tls.principal().is_none())
    }

    fn wants_write(&self) -> bool {
        let pending = !self.unsent.bytes().is_empty();
        self.tls
            .as_ref()
            .map_or(pending, |tls| tls.wants_write(pending))
    }

    fn can_receive_snapshot(&self) -> bool {
        self.tls
            .as_ref()
            .is_none_or(|tls| matches!(tls.principal(), Some(Principal::Peer(_))))
    }

    fn dispatch(&mut self, id: u64, node: &mut Node, mut request: Request) -> Result<()> {
        if let Some(channel) = &self.tls
            && !channel
                .principal()
                .is_some_and(|sender| sender.authorize(node, &mut request))
        {
            self.send(&Reply::Failed("access denied".into()).encode());
            return Ok(());
        }
        node.receive(id, request)
    }

    /// Reads what has arrived. False once the other end has closed or the connection broke.
    fn receive(&mut self, buffer: &mut [u8]) -> bool {
        self.readable = true;
        let mut encrypted = READ_BUDGET;
        let mut budget = READ_BUDGET.min(MAX_UNSENT.saturating_sub(self.received.bytes().len()));
        while budget > 0 {
            let size = buffer.len().min(budget);
            let read = match &mut self.tls {
                Some(channel) => {
                    channel.read(&mut self.stream, &mut buffer[..size], &mut encrypted)
                }
                None => self.stream.read(&mut buffer[..size]),
            };
            match read {
                Ok(0) => return false,
                Ok(read) => {
                    if !self.received.append(&buffer[..read], MAX_UNSENT) {
                        return false;
                    }
                    budget -= read;
                    // A short read emptied the socket, and polling tells when there is more. TLS
                    // may still hold decrypted bytes, which polling can't see.
                    if read < size && self.tls.is_none() {
                        self.readable = false;
                        return true;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    // TLS also stops when its budget is spent, with the rest still to read.
                    self.readable = encrypted == 0;
                    return true;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }

    /// The whole frames received so far. `None` for a frame too large to take, which ends the
    /// connection.
    fn frames(&mut self) -> Vec<Option<Vec<u8>>> {
        let mut frames = Vec::new();
        let mut at = 0;
        while let Some(len) = self.received.bytes()[at..].first_chunk() {
            let len = u64::from_le_bytes(*len);
            let Some(len) = usize::try_from(len).ok().filter(|_| len <= MAX_FRAME) else {
                frames.push(None);
                break;
            };
            let Some(frame) = self.received.bytes().get(at + 8..at + 8 + len) else {
                break;
            };
            frames.push(Some(frame.to_vec()));
            at += 8 + len;
        }
        self.received.consume(at);
        frames
    }

    fn send(&mut self, frame: &[u8]) {
        if !self.overflow {
            self.overflow = !self
                .unsent
                .append(&(frame.len() as u64).to_le_bytes(), MAX_UNSENT)
                || !self.unsent.append(frame, MAX_UNSENT);
        }
    }

    /// Writes what the network takes now. False if the connection broke, or too much waits.
    fn flush(&mut self) -> bool {
        if self.overflow {
            return false;
        }
        let mut sent = 0;
        let end = self.write_budget.min(self.unsent.bytes().len());
        while sent < end || self.tls.as_ref().is_some_and(|tls| tls.wants_write(false)) {
            let bytes = &self.unsent.bytes()[sent..end];
            let write = match &mut self.tls {
                Some(channel) => channel.write(&mut self.stream, bytes),
                None => self.stream.write(bytes),
            };
            match write {
                Ok(0) => return false,
                Ok(written) => sent += written,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        self.write_budget -= sent;
        self.unsent.consume(sent);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::put_bytes;

    #[test]
    fn queue_samples_report_the_charged_bytes_without_the_event() {
        use crate::{Cluster, Template, TenantId};

        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster {
            depth: 0,
            nodes: BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]),
        };
        let mut node = Node::open(dir.path(), 1, cluster).unwrap();
        let id = AgentId(1);
        node.add(id, TenantId(1), &Template::new(b"")).unwrap();
        node.runtime(id).campaign().unwrap();
        node.propose().unwrap();
        node.runtime(id).send(id, b"private").unwrap();
        let mut sample = Vec::new();
        node.write_queues(&mut sample).unwrap();
        let sample = String::from_utf8(sample).unwrap();
        let (timestamp, fields) = sample
            .strip_prefix("queue unix_ms=")
            .unwrap()
            .split_once(' ')
            .unwrap();
        assert!(timestamp.parse::<u64>().is_ok());
        assert_eq!(fields, "node=1 partition=0 serving=true bytes=135\n");
    }

    #[test]
    fn journal_samples_count_shared_syncs_and_reset() {
        use crate::Cluster;

        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster {
            depth: 1,
            nodes: BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]),
        };
        let mut node = Node::open(dir.path(), 1, cluster).unwrap();
        let mut log = Vec::new();
        node.write_syncs(&mut log).unwrap();
        assert!(log.is_empty());
        node.journal.as_mut().unwrap().sample = Some(JournalSample::default());
        for runtime in node.partitions.values_mut() {
            runtime.campaign().unwrap();
        }
        node.propose().unwrap();
        node.write_syncs(&mut log).unwrap();
        let sample = String::from_utf8(log).unwrap();
        assert!(sample.starts_with("journal unix_ms="));
        assert!(sample.contains(" node=1 bytes="));
        assert!(!sample.contains(" bytes=0 "));
        assert!(sample.contains(" appends=1 "));
        assert!(sample.contains(" compactions=0 syncs=1 "));

        node.propose().unwrap();
        let mut log = Vec::new();
        node.write_syncs(&mut log).unwrap();
        assert!(String::from_utf8(log).unwrap().ends_with(
            "bytes=0 appends=0 append_us=0 compactions=0 syncs=0 sync_us=0 max_sync_us=0 rewrites=0\n"
        ));
    }

    #[test]
    fn a_busy_partition_keeps_its_result_without_blocking_other_gateways() {
        use crate::agent::{Output, Status};
        use crate::{Cluster, Partition, Template, TenantId};

        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster {
            depth: 1,
            nodes: BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]),
        };
        let mut node = Node::open(dir.path(), 1, cluster).unwrap();
        let first = AgentId(0);
        let second = AgentId(2);
        assert_ne!(Partition::of(first, 1), Partition::of(second, 1));
        for id in [first, second] {
            node.add(id, TenantId(1), &Template::new(b"")).unwrap();
            let runtime = node.runtime(id);
            runtime.campaign().unwrap();
        }
        node.propose().unwrap();
        for id in [first, second] {
            node.runtime(id).send(id, b"request").unwrap();
        }
        for job in node.take_jobs().unwrap() {
            node.finish(job.answer(Status::Waiting, vec![Output::Call(vec![1])]));
        }
        let mut calls = node.propose().unwrap();
        calls.sort_by_key(|call| call.agent);
        assert_eq!(calls.len(), 2);
        let mut dispatch = Dispatch::default();
        dispatch.results.push_back((calls[0].clone(), vec![7]));
        dispatch.enqueue(calls);
        let mut gateways = Gateways::new(dir.path());
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert_eq!(dispatch.queue, [first]);
        let sent = gateways.take_results();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0.agent, second);

        dispatch.resume(&mut node).unwrap();
        dispatch.start(&mut node, &mut gateways).unwrap();
        assert!(dispatch.results.is_empty());
        assert!(dispatch.queue.is_empty());
        assert!(gateways.take_results().is_empty(), "first call sent twice");
    }

    #[test]
    fn a_replaced_leader_drops_its_scan_before_reading_the_closed_store() {
        use crate::Partition;
        use raft::eraftpb::{ConfState, Message, Snapshot, SnapshotMetadata};

        let dir = tempfile::tempdir().unwrap();
        let group = Partition::ALL;
        let mut node = crate::node::tests::elected_nodes(dir.path())
            .into_values()
            .find(|n| n.serves(group).is_some())
            .unwrap();
        let term = node.serves(group).unwrap();
        let peer = (1..=3).find(|id| *id != node.id).unwrap();
        let mut server = Server::bind(node.id, &node.cluster.nodes, None).unwrap();
        let socket = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
        server.listener.set_nonblocking(false).unwrap();
        let (mut reader, _) = server.listener.accept().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        server
            .peers
            .insert(peer, Connection::new(socket, &server, Some(peer)).unwrap());

        let mut message = Message {
            from: node.id,
            to: peer,
            term,
            snapshot: Some(Snapshot {
                data: Vec::new(),
                metadata: Some(SnapshotMetadata {
                    conf_state: Some(ConfState::from((vec![1, 2, 3], vec![]))),
                    index: 1000,
                    term,
                }),
            }),
            ..Message::default()
        };
        message.set_msg_type(MessageType::MsgSnapshot);
        let runtime = node.partitions.get_mut(&group).unwrap();
        let mut scan = Outgoing::start(
            group,
            Box::new(message.clone()),
            runtime.store_mut().unwrap().rows().unwrap(),
        )
        .unwrap();
        scan.next().unwrap();
        server.outgoing = Some(scan);

        message.term += 1;
        message.from = peer;
        message.to = node.id;
        let stage = runtime.store().unwrap().stage().unwrap();
        runtime.receive_staged(message, stage).unwrap();
        node.propose().unwrap();
        assert_eq!(node.journal.as_ref().unwrap().store_range(0), (1000, 1000));
        server.send(&mut node).unwrap();
        assert!(server.outgoing.is_none());
        assert_eq!(reader.read(&mut [0]).unwrap(), 0, "sent an obsolete block");
    }

    #[test]
    fn repeated_flushes_share_one_turns_write_budget() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut reader = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut writer = Connection::open(
            listener.accept().unwrap().0,
            &Pool::new(),
            &Pool::new(),
            None,
        )
        .unwrap();
        writer.write_budget = 9;
        writer.send(&[1]);
        writer.send(&[2]);
        assert!(writer.flush());
        assert!(writer.flush());
        assert_eq!(writer.unsent.bytes().len(), 9);
        writer.write_budget = READ_BUDGET;
        assert!(writer.flush());
        let mut replies = [0; 18];
        reader.read_exact(&mut replies).unwrap();
        assert_eq!((replies[8], replies[17]), (1, 2));
    }

    #[test]
    fn frames_larger_than_a_read_budget_span_turns() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut writer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut reader = Connection::open(
            listener.accept().unwrap().0,
            &Pool::new(),
            &Pool::new(),
            None,
        )
        .unwrap();
        let payload = vec![7; READ_BUDGET * 2];
        let mut bytes = Vec::new();
        put_bytes(&mut bytes, &payload);
        bytes.extend((MAX_FRAME + 1).to_le_bytes());
        let sender = std::thread::spawn(move || writer.write_all(&bytes).unwrap());
        let mut frames = Vec::new();
        let mut turns = 0;
        let start = Instant::now();
        while frames.len() < 2 {
            assert!(start.elapsed() < Duration::from_secs(5));
            let before = reader.received.bytes().len();
            let open = reader.receive(&mut vec![0; READ_SIZE]);
            assert!(reader.received.bytes().len() - before <= READ_BUDGET);
            frames.extend(reader.frames());
            turns += 1;
            if !open {
                break;
            }
            std::thread::yield_now();
        }
        sender.join().unwrap();
        assert!(turns >= 3);
        assert_eq!(frames, [Some(payload), None]);
    }
}

#[cfg(test)]
mod persistence_tests;
