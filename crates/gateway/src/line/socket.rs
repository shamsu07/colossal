//! A TCP connection that takes what it hasn't sent with it when it closes.
//!
//! Otherwise the system goes on sending for a while after a call was given up, and even after the
//! gateway's end. A call that nobody knows about would then happen after someone has looked and
//! found nothing.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use rustix::net::sockopt::set_socket_linger;
use ureq::Error;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, LazyBuffers, NextTimeout, ShutdownHandle, Transport,
};

pub(super) struct Socket {
    stream: Arc<TcpStream>,
    buffers: LazyBuffers,
}

impl Socket {
    /// Tries the addresses in turn, each for its share of the time that is left.
    pub(super) fn connect(details: &ConnectionDetails) -> Result<Self, Error> {
        let began = Instant::now();
        let mut last = Error::HostNotFound;
        let mut others = u32::try_from(details.addrs.len()).unwrap_or(u32::MAX);
        for address in &details.addrs {
            let share = left(details.timeout, details.timeout, began)? / others;
            others -= 1;
            match TcpStream::connect_timeout(address, share.max(Duration::from_millis(1))) {
                Ok(stream) => return Self::new(stream, details),
                Err(error) => last = Error::Io(error),
            }
        }
        Err(last)
    }

    fn new(stream: TcpStream, details: &ConnectionDetails) -> Result<Self, Error> {
        stream.set_nodelay(true)?;
        set_socket_linger(&stream, Some(Duration::ZERO)).map_err(io::Error::from)?;
        let stream = Arc::new(stream);
        let weak = Arc::downgrade(&stream);
        (details.register_shutdown)(weak as Weak<dyn ShutdownHandle>)?;
        let config = details.config;
        let buffers = LazyBuffers::new(config.input_buffer_size(), config.output_buffer_size());
        Ok(Self { stream, buffers })
    }
}

/// The time for the next read or write: what it may take itself, or what is left for all of the
/// call.
fn left(each: NextTimeout, whole: NextTimeout, began: Instant) -> Result<Duration, Error> {
    let whole_left = whole.after.saturating_sub(began.elapsed());
    if whole_left.is_zero() {
        return Err(Error::Timeout(whole.reason));
    }
    Ok(whole_left.min(*each.after))
}

/// macOS refuses this once the other side has closed. What there is to read then comes at once.
fn accept_closed(set: io::Result<()>) -> io::Result<()> {
    match set {
        Err(error) if error.kind() != io::ErrorKind::InvalidInput => Err(error),
        Ok(()) | Err(_) => Ok(()),
    }
}

fn is_over(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

impl Transport for Socket {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        let began = Instant::now();
        let mut rest = &self.buffers.output()[..amount];
        let mut stream = &*self.stream;
        while !rest.is_empty() {
            let limit = left(timeout.for_write(), timeout, began)?;
            accept_closed(stream.set_write_timeout(Some(limit)))?;
            match stream.write(rest) {
                Ok(0) => return Err(Error::Io(io::ErrorKind::WriteZero.into())),
                Ok(written) => rest = &rest[written..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if is_over(&error) => {
                    return Err(Error::Timeout(timeout.for_write().reason));
                }
                Err(error) => return Err(Error::Io(error)),
            }
        }
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let began = Instant::now();
        let input = self.buffers.input_append_buf();
        let mut stream = &*self.stream;
        loop {
            let limit = left(timeout.for_read(), timeout, began)?;
            accept_closed(stream.set_read_timeout(Some(limit)))?;
            match stream.read(input) {
                Ok(read) => {
                    self.buffers.input_appended(read);
                    return Ok(read > 0);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if is_over(&error) => {
                    return Err(Error::Timeout(timeout.for_read().reason));
                }
                Err(error) => return Err(Error::Io(error)),
            }
        }
    }

    /// Whether the server has neither closed it nor said anything that nobody asked for.
    fn is_open(&mut self) -> bool {
        let is_quiet = || -> io::Result<bool> {
            self.stream.set_nonblocking(true)?;
            let peeked = self.stream.peek(&mut [0]);
            self.stream.set_nonblocking(false)?;
            Ok(matches!(peeked, Err(error) if error.kind() == io::ErrorKind::WouldBlock))
        };
        is_quiet().unwrap_or(false)
    }
}

impl fmt::Debug for Socket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Socket").finish_non_exhaustive()
    }
}
