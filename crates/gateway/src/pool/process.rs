//! A gateway's process, as the node sees it: a connection that is never waited for.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::mem;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};

use rustix::event::{PollFd, PollFlags};

use super::Setup;
use crate::bytes::Unreadable;
use crate::serve::ANSWERS;
use crate::wire::{self, Order, Report};

/// What is read from one gateway before the others get their turn.
const READ_AT_ONCE: usize = 1 << 20;

pub(super) struct Process {
    child: Child,
    node: UnixStream,
    received: Vec<u8>,
    /// How much of it has been taken.
    taken: usize,
    unsent: VecDeque<Vec<u8>>,
    /// How much of the first of them is on its way.
    written: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Connection {
    Open,
    Closed,
}

impl Process {
    /// The process gets nothing of the node's but its end of the connection, and the lock.
    pub(super) fn start(setup: &Setup) -> io::Result<Self> {
        let (node, gateway) = UnixStream::pair()?;
        let mut command = Command::new(&setup.program);
        command
            .arg(format!("{ANSWERS}{}", setup.answers))
            .env_clear()
            // Ctrl-C at the node's terminal is not for its calls, which it waits for.
            .process_group(0)
            .stdin(OwnedFd::from(gateway))
            .stdout(setup.lock.try_clone()?);
        Self::new(command, node)
    }

    fn new(mut command: Command, node: UnixStream) -> io::Result<Self> {
        node.set_nonblocking(true)?;
        let child = command.stderr(Stdio::null()).spawn()?;
        Ok(Self {
            child,
            node,
            received: Vec::new(),
            taken: 0,
            unsent: VecDeque::new(),
            written: 0,
        })
    }

    /// Sends what the connection takes now, and the rest with [`Self::exchange`].
    pub(super) fn send(&mut self, order: &Order) {
        self.unsent.push_back(wire::encode(order));
    }

    fn flush(&mut self) -> io::Result<()> {
        while let Some(frame) = self.unsent.front() {
            match self.node.write(&frame[self.written..]) {
                Ok(written) => self.written += written,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
            if self.written == frame.len() {
                self.unsent.pop_front();
                self.written = 0;
            }
        }
        Ok(())
    }

    /// Moves bytes both ways, as far as that goes without waiting.
    pub(super) fn exchange(&mut self) -> Connection {
        // What it said before it ended is still there to read.
        let is_open = self.flush().is_ok();
        self.received.drain(..mem::take(&mut self.taken));
        let mut buffer = [0; 16 << 10];
        let most = self.received.len() + READ_AT_ONCE;
        while self.received.len() < most {
            match self.node.read(&mut buffer) {
                Ok(0) => return Connection::Closed,
                Ok(read) => self.received.extend(&buffer[..read]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock && is_open => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Connection::Closed,
            }
        }
        Connection::Open
    }

    pub(super) fn take_report(&mut self) -> Result<Option<Report>, Unreadable> {
        let Some((report, len)) = wire::first(&self.received[self.taken..])? else {
            return Ok(None);
        };
        // To move the rest up each time would let a gateway hold up the node with many small
        // frames.
        self.taken += len;
        if self.taken == self.received.len() {
            self.taken = 0;
            self.received = Vec::new();
        }
        Ok(Some(report))
    }

    pub(super) fn poll_fd(&self) -> PollFd<'_> {
        let mut flags = PollFlags::IN;
        flags.set(PollFlags::OUT, !self.unsent.is_empty());
        PollFd::new(&self.node, flags)
    }

    /// Whether the system has ended it and closed its connections.
    pub(super) fn has_ended(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    /// The system takes a while, so ask [`Self::has_ended`] later.
    pub(super) fn kill(&mut self) {
        // It fails only if the process has ended and nobody has asked yet.
        let _ = self.child.kill();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
impl Process {
    /// A process of the system that does nothing, and the other end of its connection.
    pub(super) fn played() -> (Self, UnixStream) {
        let (node, gateway) = UnixStream::pair().unwrap();
        let mut command = Command::new("/bin/sleep");
        command.arg("60").stdout(Stdio::null());
        (Self::new(command, node).unwrap(), gateway)
    }
}
