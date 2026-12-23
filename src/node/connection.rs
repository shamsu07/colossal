//! One non-blocking socket to a peer or client: its TLS session, its bounded buffers and the frames
//! in them. A turn reads and writes at most `READ_BUDGET` bytes, so no socket starves the rest.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Instant;

use rustix::io::{Errno, FdFlags, fcntl_setfd};
use rustix::net::{AddressFamily, SocketType, sockopt};

use super::Node;
use super::auth::{Channel, Principal};
use super::buffer::{Buffer, Pool};
use super::wire::{Reply, Request};
use crate::Result;

/// Bounds what a peer or client can make a node allocate.
pub(super) const MAX_FRAME: u64 = 64 << 20;
/// A connection with more than this waiting to be sent is given up on.
const MAX_UNSENT: usize = (64 << 20) + 8;
/// Return to Raft and the workers even if one peer can keep the socket readable.
pub(super) const READ_BUDGET: usize = 256 << 10;
pub(super) const READ_SIZE: usize = 64 << 10;

pub(super) struct Connection {
    pub(super) tls: Option<Box<Channel>>,
    pub(super) stream: TcpStream,
    pub(super) received: Buffer,
    pub(super) unsent: Buffer,
    pub(super) write_budget: usize,
    overflow: bool,
    /// Whether to read this turn: the socket is ready, or the last read stopped early.
    pub(super) readable: bool,
    /// When the peer that this was dialled to last sent something on a connection of its own.
    pub(super) heard: Instant,
}

/// Starts connecting to `address`. A machine that is off doesn't answer, and the node's loop can't
/// wait for it. Until the other end accepts, reads and writes would block.
pub(super) fn dial(address: &SocketAddr) -> io::Result<TcpStream> {
    let family = match address {
        SocketAddr::V4(_) => AddressFamily::INET,
        SocketAddr::V6(_) => AddressFamily::INET6,
    };
    let socket = rustix::net::socket(family, SocketType::STREAM, None)?;
    // Workers and gateways must not inherit it.
    fcntl_setfd(&socket, FdFlags::CLOEXEC)?;
    let stream = TcpStream::from(socket);
    stream.set_nonblocking(true)?;
    match rustix::net::connect(&stream, address) {
        Ok(()) | Err(Errno::INPROGRESS) => Ok(stream),
        Err(err) => Err(err.into()),
    }
}

/// Whether a socket can't go on yet. macOS says that one still connecting isn't connected.
fn is_waiting(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::NotConnected
    )
}

impl Connection {
    pub(super) fn open(
        stream: TcpStream,
        input: &Pool,
        output: &Pool,
        tls: Option<Channel>,
    ) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        stream.set_nodelay(true)?;
        // The other end may vanish without closing it, which would keep its place taken.
        sockopt::set_socket_keepalive(&stream, true)?;
        Ok(Self {
            stream,
            tls: tls.map(Box::new),
            received: input.buffer(),
            unsent: output.buffer(),
            write_budget: READ_BUDGET,
            overflow: false,
            readable: true,
            heard: Instant::now(),
        })
    }

    /// A handshake is read every turn, so that one that stalls times out.
    pub(super) fn wants_read(&self) -> bool {
        self.readable
            || self
                .tls
                .as_ref()
                .is_some_and(|tls| tls.principal().is_none())
    }

    pub(super) fn wants_write(&self) -> bool {
        let pending = self.unsent.len() > 0;
        self.tls
            .as_ref()
            .map_or(pending, |tls| tls.wants_write(pending))
    }

    pub(super) fn can_receive_snapshot(&self) -> bool {
        self.tls
            .as_ref()
            .is_none_or(|tls| matches!(tls.principal(), Some(Principal::Peer(_))))
    }

    pub(super) fn dispatch(
        &mut self,
        id: u64,
        node: &mut Node,
        mut request: Request,
    ) -> Result<()> {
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
    pub(super) fn receive(&mut self, buffer: &mut [u8]) -> bool {
        self.readable = true;
        let mut encrypted = READ_BUDGET;
        let mut budget = READ_BUDGET.min(MAX_UNSENT.saturating_sub(self.received.len()));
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
                    // takes the socket's bytes in smaller pieces.
                    if read < size && self.tls.is_none() {
                        self.readable = false;
                        return true;
                    }
                }
                Err(err) if is_waiting(&err) => {
                    self.readable = false;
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
    pub(super) fn frames(&mut self) -> Vec<Option<Vec<u8>>> {
        let mut frames = Vec::new();
        let mut at = 0;
        let received = self.received.all();
        while let Some(len) = received[at..].first_chunk() {
            let len = u64::from_le_bytes(*len);
            let Some(len) = usize::try_from(len).ok().filter(|_| len <= MAX_FRAME) else {
                frames.push(None);
                break;
            };
            let Some(frame) = received.get(at + 8..at + 8 + len) else {
                break;
            };
            frames.push(Some(frame.to_vec()));
            at += 8 + len;
        }
        self.received.consume(at);
        frames
    }

    /// Whether a client has sent part of a request. A busy node takes several turns to read one.
    pub(super) fn is_receiving(&self) -> bool {
        let frame = self.received.front().get(8..);
        frame.is_some_and(Request::client_frame)
    }

    pub(super) fn send(&mut self, frame: &[u8]) {
        if !self.overflow {
            self.overflow = !self
                .unsent
                .append(&(frame.len() as u64).to_le_bytes(), MAX_UNSENT)
                || !self.unsent.append(frame, MAX_UNSENT);
        }
    }

    /// Writes what the network takes now. False if the connection broke, or too much waits.
    pub(super) fn flush(&mut self) -> bool {
        if self.overflow {
            return false;
        }
        loop {
            let bytes = self.unsent.front();
            let bytes = &bytes[..bytes.len().min(self.write_budget)];
            if bytes.is_empty() && !self.tls.as_ref().is_some_and(|tls| tls.wants_write(false)) {
                return true;
            }
            let write = match &mut self.tls {
                Some(channel) => channel.write(&mut self.stream, bytes),
                None => self.stream.write(bytes),
            };
            match write {
                Ok(0) => return false,
                Ok(written) => {
                    self.write_budget -= written;
                    self.unsent.consume(written);
                }
                Err(err) if is_waiting(&err) => return true,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    use rustix::io::fcntl_getfd;

    use super::*;
    use crate::record::{put_bytes, read_frame};

    #[test]
    fn a_dialled_connection_sends_once_the_other_end_accepts() {
        let open = |stream| Connection::open(stream, &Pool::new(), &Pool::new(), None);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let start = Instant::now();
        let stream = dial(&address).unwrap();
        assert!(fcntl_getfd(&stream).unwrap().contains(FdFlags::CLOEXEC));
        let mut connection = open(stream).unwrap();
        connection.send(&[7]);
        while connection.unsent.len() > 0 {
            assert!(connection.receive(&mut [0; 16]) && connection.flush());
            assert!(start.elapsed() < Duration::from_secs(5));
        }
        let (mut accepted, _) = listener.accept().unwrap();
        assert_eq!(read_frame(&mut accepted, MAX_FRAME).unwrap(), [7]);

        drop(listener);
        if let Ok(mut refused) = dial(&address).and_then(open) {
            while refused.receive(&mut [0; 16]) {
                assert!(start.elapsed() < Duration::from_secs(5));
            }
        }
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
        assert_eq!(writer.unsent.len(), 9);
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
            let before = reader.received.len();
            let open = reader.receive(&mut vec![0; READ_SIZE]);
            assert!(reader.received.len() - before <= READ_BUDGET);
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
