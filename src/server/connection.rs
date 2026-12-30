//! One connection to another machine: TLS, and in it frames, each a message with its length before
//! it. An empty one only says that its sender is there. Nothing here waits, and a turn takes and gives
//! only so much, so that no connection holds up the others.

use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use colossal_node::{Message, NodeId};
use rustix::event::PollFlags;
use rustix::io::{Errno, FdFlags, fcntl_setfd};
use rustix::net::{AddressFamily, SocketType, sockopt};

use super::keys::Keys;
use super::live::Live;

/// The longest message that is taken. The largest record, a program, is well below it.
const MAX_FRAME: usize = 64 << 20;
/// What may wait to be sent. A message that comes on top of more is lost.
const MAX_UNSENT: usize = 64 << 20;
/// What is read or written in one turn, about.
const BUDGET: usize = 256 << 10;
/// What rustls asks a socket for at once. Less than that means that there was no more.
const READ: usize = 4 << 10;
/// Whoever hasn't proved by then who it is never does.
pub(super) const HANDSHAKE: Duration = Duration::from_secs(5);

/// What a frame begins with that is for the server itself. No message of the node does.
const LIVE: u8 = u8::MAX;

/// What one machine says to another.
#[derive(Debug, PartialEq)]
pub(super) enum Word {
    Node(Message),
    Live(Live),
}

pub(super) struct Connection {
    stream: TcpStream,
    session: rustls::Connection,
    stage: Stage,
    /// Frames, the last of them in part.
    received: Vec<u8>,
    unsent: VecDeque<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Nothing is said, and nothing believed.
    Handshake { since: Instant },
    /// The other end has proved that it is this machine.
    Open(NodeId),
}

/// Begins to connect. A machine that is off doesn't answer, and nobody can wait for that.
pub(super) fn dial(address: &SocketAddr) -> io::Result<TcpStream> {
    let family = match address {
        SocketAddr::V4(_) => AddressFamily::INET,
        SocketAddr::V6(_) => AddressFamily::INET6,
    };
    let socket = rustix::net::socket(family, SocketType::STREAM, None)?;
    // No worker or gateway may inherit it.
    fcntl_setfd(&socket, FdFlags::CLOEXEC)?;
    let stream = TcpStream::from(socket);
    // Now, since a socket that was refused takes no options any more.
    prepare(&stream)?;
    match rustix::net::connect(&stream, address) {
        Ok(()) | Err(Errno::INPROGRESS) => Ok(stream),
        Err(error) => Err(error.into()),
    }
}

/// Sets up a socket, before anything is done with it.
pub(super) fn prepare(stream: &TcpStream) -> io::Result<()> {
    stream.set_nonblocking(true)?;
    stream.set_nodelay(true)?;
    // The other end may be gone without a word.
    Ok(sockopt::set_socket_keepalive(stream, true)?)
}

impl Connection {
    /// The socket has to come from [`dial`], or be [`prepare`]d.
    pub(super) fn new(stream: TcpStream, session: rustls::Connection) -> Self {
        let since = Instant::now();
        Self {
            stream,
            session,
            stage: Stage::Handshake { since },
            received: Vec::new(),
            unsent: VecDeque::new(),
        }
    }

    pub(super) fn stream(&self) -> &TcpStream {
        &self.stream
    }

    /// What to wait for.
    pub(super) fn interest(&self) -> PollFlags {
        let has_more = self.machine().is_some() && !self.unsent.is_empty();
        if has_more || self.session.wants_write() {
            PollFlags::IN | PollFlags::OUT
        } else {
            PollFlags::IN
        }
    }

    /// Who is at the other end, once that is proved.
    pub(super) fn machine(&self) -> Option<NodeId> {
        match self.stage {
            Stage::Handshake { .. } => None,
            Stage::Open(machine) => Some(machine),
        }
    }

    /// Whether the other end takes too long to prove who it is.
    pub(super) fn is_late(&self, now: Instant) -> bool {
        matches!(self.stage, Stage::Handshake { since } if now.duration_since(since) >= HANDSHAKE)
    }

    /// The messages that are whole by now, or None if the other end said nothing. After an error the
    /// connection is of no use any more.
    pub(super) fn receive(&mut self, keys: &Keys) -> io::Result<Option<Vec<Word>>> {
        let mut budget = BUDGET;
        while budget > 0 {
            let read = match self.session.read_tls(&mut self.stream) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(read) => read,
                Err(error) if is_waiting(&error) => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            self.decrypt(keys)?;
            if read < READ {
                break;
            }
            budget = budget.saturating_sub(read);
        }
        self.take_words()
    }

    fn decrypt(&mut self, keys: &Keys) -> io::Result<()> {
        let state = match self.session.process_new_packets() {
            Ok(state) => state,
            Err(error) => {
                // This tells the other end why.
                let _ = self.session.write_tls(&mut self.stream);
                return Err(io::Error::new(ErrorKind::InvalidData, error));
            }
        };
        let start = self.received.len();
        self.received
            .resize(start + state.plaintext_bytes_to_read(), 0);
        self.session
            .reader()
            .read_exact(&mut self.received[start..])?;
        if self.machine().is_none() && !self.session.is_handshaking() {
            let machine = keys.identify(&self.session);
            self.stage = Stage::Open(machine.ok_or(ErrorKind::PermissionDenied)?);
        }
        Ok(())
    }

    fn take_words(&mut self) -> io::Result<Option<Vec<Word>>> {
        let mut words = Vec::new();
        let mut rest = self.received.as_slice();
        while let Some((length, after)) = rest.split_first_chunk() {
            let length = usize::try_from(u32::from_le_bytes(*length)).unwrap_or(usize::MAX);
            if length > MAX_FRAME {
                return Err(ErrorKind::InvalidData.into());
            }
            let Some((frame, after)) = after.split_at_checked(length) else {
                break;
            };
            if !frame.is_empty() {
                words.push(Word::decode(frame)?);
            }
            rest = after;
        }
        let used = self.received.len() - rest.len();
        self.received.drain(..used);
        if self.received.len() < BUDGET {
            self.received.shrink_to(BUDGET);
        }
        Ok((used > 0).then_some(words))
    }

    /// Says that this machine is there, unless it is about to say more.
    pub(super) fn greet(&mut self) {
        if self.unsent.is_empty() {
            self.unsent.extend(0_u32.to_le_bytes());
        }
    }

    /// Puts a frame behind the others. It is lost if too much waits already, or if no machine would
    /// take it.
    pub(super) fn send(&mut self, frame: &[u8]) {
        let is_full = !self.unsent.is_empty() && self.unsent.len() + frame.len() > MAX_UNSENT;
        if let Ok(length) = u32::try_from(frame.len())
            && frame.len() <= MAX_FRAME
            && !is_full
        {
            self.unsent.extend(length.to_le_bytes());
            self.unsent.extend(frame);
        }
    }

    /// Writes what the network takes now. After an error the connection is of no use any more.
    pub(super) fn flush(&mut self) -> io::Result<()> {
        let mut budget = BUDGET;
        loop {
            while self.session.wants_write() {
                match self.session.write_tls(&mut self.stream) {
                    Ok(0) => return Err(ErrorKind::WriteZero.into()),
                    Ok(_) => {}
                    Err(error) if is_waiting(&error) => return Ok(()),
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            let next = self.unsent.as_slices().0;
            let next = &next[..next.len().min(budget)];
            // Until the other end has proved who it is, nothing leaves this machine.
            if next.is_empty() || self.machine().is_none() {
                return Ok(());
            }
            let taken = self.session.writer().write(next)?;
            budget -= taken;
            self.unsent.drain(..taken);
            if self.unsent.len() < BUDGET {
                self.unsent.shrink_to(BUDGET);
            }
        }
    }
}

impl Word {
    fn decode(frame: &[u8]) -> io::Result<Self> {
        if let Some((&LIVE, live)) = frame.split_first() {
            let live = postcard::from_bytes(live).map(Self::Live);
            return live.map_err(|error| io::Error::new(ErrorKind::InvalidData, error));
        }
        let message = Message::decode(frame).map(Self::Node);
        message.map_err(|error| io::Error::new(ErrorKind::InvalidData, error))
    }
}

/// The frame of what goes past the node.
pub(super) fn frame(live: &Live) -> Vec<u8> {
    postcard::to_extend(live, vec![LIVE]).expect("a Vec takes everything")
}

#[cfg(test)]
impl Connection {
    /// The bytes that wait to be sent.
    pub(super) fn unsent(&self) -> usize {
        self.unsent.len()
    }

    /// The bytes of a message that isn't whole yet.
    pub(super) fn received(&self) -> usize {
        self.received.len()
    }
}

/// Whether a socket can't go on yet. macOS says of one that still connects that it isn't connected.
fn is_waiting(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::WouldBlock | ErrorKind::NotConnected
    )
}
