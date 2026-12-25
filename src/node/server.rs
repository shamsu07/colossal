//! One thread drives Raft and TCP, while writer threads persist the batches that the groups share
//! and sync checkpoints. The event loop polls its sockets, the writers and its workers' pipes until
//! the next tick, hands the node what arrives, starts its agents' steps and makes their calls, and
//! sends what it produces, framed as in `record`. External addresses require mutual TLS.
//! Plaintext mode trusts every local caller, including peers.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::mem;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use colossal_log::JournalSample;
use raft::eraftpb::MessageType;
use rustix::event::{self, PollFd, PollFlags, Timespec};
use rustix::io::Errno;

use self::dispatch::Dispatch;
use super::Node;
use super::auth::{Channel, Tls, require_loopback};
use super::buffer::Pool;
use super::connection::{self, Connection, READ_BUDGET, READ_SIZE};
use super::transfer::{self, Incoming, Outgoing};
use super::wire::{Reply, Request};
use super::writer::{self, Barrier, Work, Writer};
use crate::gateway::{Gateways, raise_open_files};
use crate::worker::Workers;
use crate::{Call, Error, Result};

/// etcd's heartbeat interval, so a leader that goes quiet is replaced in one to two seconds.
const TICK: Duration = Duration::from_millis(100);
/// How long to wait before dialling a peer again.
const RECONNECT: Duration = Duration::from_secs(1);
/// How long a peer may stay silent before its connection is given up on, as in etcd. A machine that
/// loses power doesn't close it, and once the machine is back, TCP can take a minute to notice.
const SILENCE: Duration = Duration::from_secs(5);
/// How often a client hears that its answer is to come. It leaves after 2 seconds of silence, and
/// ticks can't time this, since they fall behind when a turn takes long.
const PENDING: Duration = Duration::from_millis(500);
/// The bytes of messages that a group takes while its disk is busy. It holds a leader's window of
/// 16 appends twice over, since dropping one makes Raft stop and look for where to go on.
const READ_AHEAD: usize = 32 << 20;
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
        raise_open_files()?;
        let server = Server::bind(self.id, &self.cluster.nodes, tls)?;
        let result = Writer::run(writer::persist, |writer| {
            self.run_server(server, worker, gateways, writer)
        });
        // Losing the worker pool can strand jobs already handed to it.
        self.stopped = true;
        result
    }

    #[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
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
        let mut checked = Instant::now();
        let mut pending = checked;
        let mut claimed = false;
        loop {
            let sync = !self.syncing.is_empty() && self.next_sync > checked;
            let sync = sync.then_some(self.next_sync);
            // Nothing else may wake the loop to journal what it claimed at its end.
            let claims = claimed.then_some(checked);
            let deadlines = [workers.deadline(), gateways.deadline(), sync, claims];
            let deadline = deadlines.into_iter().flatten().fold(next, Instant::min);
            let previous = self.tokens;
            server.wait(
                workers
                    .poll_fds()
                    .chain(gateways.poll_fds())
                    .chain(writer.poll_fds(self.syncing.start)),
                deadline,
            )?;
            let calls = self.complete_sync(writer)?;
            dispatch.enqueue(self, calls);
            server.receive(self)?;
            // A quorum reply can commit an already durable input. Flush its
            // receipt before the next batch can block on a different disk sync.
            self.collect_receipts();
            if !self.replies.is_empty() {
                server.send_replies(self.replies.drain(..));
            }
            if Instant::now() >= pending {
                server.send_pending(self);
                pending = Instant::now() + PENDING;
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
            for (call, part) in gateways.take_parts() {
                self.previews.add(call, &part);
            }
            for (call, result) in gateways.take_results() {
                dispatch.returned(self, call, result)?;
            }
            dispatch.resume(self)?;
            self.fill_batch(&mut workers, until, previous)?;
            checked = Instant::now();
            let calls = if self.can_sync() {
                self.start_sync(writer, &mut server)?
            } else {
                // A follower's disk may be ready before this one is.
                self.replicate(&mut server)?
            };
            dispatch.enqueue(self, calls);
            server.send(self)?;
            claimed = dispatch.start(self, &mut gateways)?;
            workers.dispatch()?;
            for job in self.take_within(workers.room())? {
                workers.start(job)?;
            }
        }
    }

    /// Proposes what this node has taken, and sends the followers what it leads.
    fn replicate(&mut self, server: &mut Server) -> Result<Vec<Call>> {
        self.check_running()?;
        self.stopped = true;
        let calls = self.prepare_batch(|peer, request| {
            // Never wait for a connect before submitting our own journal.
            let Some(connection) = server.peers.get_mut(&peer) else {
                return false;
            };
            connection.send(&request.encode());
            true
        })?;
        server.peers.retain(|_, connection| connection.flush());
        self.stopped = false;
        Ok(calls)
    }

    fn start_sync(&mut self, writer: &Writer, server: &mut Server) -> Result<Vec<Call>> {
        let calls = self.replicate(server)?;
        self.stopped = true;
        for (read, runtime) in server.read_ahead.iter_mut().zip(self.partitions.values()) {
            if runtime.store().is_some() {
                *read = 0;
            }
        }
        let alone = self.must_sync_alone();
        let mut batch = mem::take(&mut self.prepared);
        for (&partition, runtime) in &mut self.partitions {
            if let Some(checkpoint) = runtime.take_checkpoint() {
                writer.sync(Barrier::Checkpoint(partition, checkpoint))?;
            }
        }
        for group in self.take_batch() {
            if group.install.is_some() {
                writer.sync(Barrier::Install(group))?;
            } else {
                batch.push(group);
            }
        }
        let journal = self.journal.as_mut().ok_or(Error::Stopped)?;
        if let Some(next) = self.next.take() {
            journal.give_next(next);
        }
        if let Some(next) = journal.start_next() {
            writer.sync(Barrier::Next(next))?;
        }
        if !batch.is_empty() {
            if let Some(timing) = &mut self.timing {
                timing.submit();
            }
            let work = if alone {
                Work::Alone(self.journal.take().ok_or(Error::Stopped)?)
            } else {
                Work::Beside(journal.stage(writer::take_writes(&mut batch)))
            };
            writer.commit(self.syncing.end, (work, batch))?;
            self.syncing.end += 1;
            self.next_sync = Instant::now() + writer::STAGGER;
        }
        self.stopped = false;
        Ok(calls)
    }

    fn complete_sync(&mut self, writer: &Writer) -> Result<Vec<Call>> {
        self.check_running()?;
        self.stopped = true;
        while let Some(barrier) = writer.synced()? {
            match barrier {
                Barrier::Checkpoint(partition, checkpoint) => {
                    let runtime = self.partitions.get_mut(&partition).expect("local group");
                    runtime.checkpointed(checkpoint)?;
                }
                Barrier::Install(group) => self.prepared.push(group),
                Barrier::Next(next) if next.is_ready() => self.next = Some(next),
                next @ Barrier::Next(_) => writer.sync(next)?,
            }
        }
        let mut calls = Vec::new();
        while !self.syncing.is_empty() {
            let completion = writer.committed(self.syncing.start)?;
            if let Some(timing) = &mut self.timing {
                timing.poll(completion.is_some());
            }
            let Some((work, batch)) = completion else {
                break;
            };
            self.syncing.start += 1;
            match work {
                Work::Beside(append) => {
                    let journal = self.journal.as_mut().ok_or(Error::Stopped)?;
                    journal.appended(&append);
                }
                Work::Alone(journal) => self.journal = Some(journal),
            }
            calls.extend(self.persisted(batch)?);
        }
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
            let jobs = self.take_within(workers.room())?;
            let lone_input = self.can_sync()
                && pass == 0
                && matches!(jobs.as_slice(), [job] if job.response.is_none()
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
        let sample = mem::take(sample);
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
    /// Whether a connection may be waiting to be accepted.
    dialled: bool,
    /// Connections from peers and clients, by a number of our own.
    accepted: BTreeMap<u64, Connection>,
    connections: u64,
    /// Connections to peers, opened when there is something to send.
    peers: BTreeMap<u64, Connection>,
    /// When each peer was last dialled.
    tried: BTreeMap<u64, Instant>,
    /// What one read takes from a socket, shared so that a quiet connection costs nothing.
    scratch: Box<[u8]>,
}

impl Server {
    /// Wraps a socket accepted, or dialled to `peer`.
    fn connection(&self, stream: TcpStream, peer: Option<u64>) -> io::Result<Connection> {
        let tls = self
            .tls
            .as_ref()
            .map(|tls| Channel::new(tls, peer))
            .transpose()?;
        Connection::open(stream, &self.input, &self.output, tls)
    }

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
            dialled: false,
            accepted: BTreeMap::new(),
            connections: 0,
            peers: BTreeMap::new(),
            tried: BTreeMap::new(),
            scratch: vec![0; READ_SIZE].into(),
        })
    }

    fn accept(&mut self) {
        for _ in 0..ACCEPT_BUDGET {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if self.accepted.len() < MAX_CONNECTIONS
                        && let Ok(connection) = self.connection(stream, None)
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
                .is_some_and(|connection| connection.unsent.len() == 0)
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
        let mut ready = fds[first - 1..].iter().map(|fd| !fd.revents().is_empty());
        let dialled = ready.next().expect("the listener is polled");
        let ready: Vec<bool> = ready.collect();
        let connections = self.accepted.values_mut().chain(self.peers.values_mut());
        for (connection, ready) in connections.zip(ready) {
            connection.readable |= ready;
            connection.write_budget = READ_BUDGET;
        }
        self.dialled = dialled;
        Ok(())
    }

    #[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
    fn receive(&mut self, node: &mut Node) -> Result<()> {
        if mem::take(&mut self.dialled) {
            self.accept();
        }
        self.incoming.expire();
        let now = Instant::now();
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
                    if let Request::Raft(_, message) = &request
                        && let Some(peer) = self.peers.get_mut(&message.from)
                    {
                        peer.heard = now;
                    }
                    // Multiplexed peers can be carrying heartbeats for healthy groups.
                    // Limit the entries that each follower takes (plus a final whole frame) behind
                    // the writer. Raft retries the rest on its own. Without an answer to its
                    // heartbeats, a leader would step down.
                    if let Request::Raft(group, message) = &request
                        && message.msg_type() == MessageType::MsgAppend
                        && let Some(runtime) = node.partitions.get(group)
                        && (runtime.store().is_none()
                            || !node.can_sync() && !runtime.leads(message.term))
                    {
                        let index = usize::try_from(group.prefix).expect("local partition");
                        let bytes = &mut self.read_ahead[index];
                        if *bytes >= READ_AHEAD {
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
            let open = now.saturating_duration_since(connection.heard) < SILENCE
                && (!connection.wants_read() || connection.receive(&mut self.scratch));
            connection.received.consume(connection.received.len());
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
                        // Its flush would wait for the sync. Raft asks again.
                        && !store.is_syncing()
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

    /// Tells each client that `node` owes an answer, or that is still sending its request, that the
    /// node is there.
    fn send_pending(&mut self, node: &Node) {
        let mut waiting = node.waiting();
        let sending = self.accepted.iter().filter(|(_, it)| it.is_receiving());
        waiting.extend(sending.map(|(&id, _)| id));
        self.send_replies(waiting.into_iter().map(|id| (id, Reply::Pending)));
    }

    /// Send at most one block per turn. Heartbeats and append responses take priority.
    fn send_block(&mut self, node: &mut Node) -> Result<()> {
        let Some(transfer) = &mut self.outgoing else {
            return Ok(());
        };
        let connection = self.peers.get_mut(&transfer.peer).expect("checked above");
        if connection.unsent.len() < transfer::CHUNK {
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
                .tried
                .get(&peer)
                .is_some_and(|at| at.elapsed() < RECONNECT)
        {
            return;
        }
        let Some(address) = self.nodes.get(&peer) else {
            return;
        };
        self.tried.insert(peer, Instant::now());
        let dialled =
            connection::dial(address).and_then(|stream| self.connection(stream, Some(peer)));
        if let Ok(connection) = dialled {
            self.peers.insert(peer, connection);
        }
    }
}

mod dispatch;
#[cfg(test)]
mod persistence_tests;
#[cfg(test)]
mod tests;
