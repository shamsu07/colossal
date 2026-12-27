//! A worker's process, as the node sees it: a connection that is never waited for, and the time
//! that the process has used.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::time::Duration;
use std::{io, mem};

use colossal_loader::Code;
use rustix::event::{PollFd, PollFlags};
use rustix::process::{Pid, Signal, kill_process};

use crate::wire::{Awaited, Reply, invalid};

/// What is read from one worker before the others get their turn.
const READ_AT_ONCE: usize = 1 << 20;

pub(super) struct Process {
    child: Child,
    node: UnixStream,
    clock: Clock,
    received: Vec<u8>,
    /// How much of it has been taken.
    taken: usize,
    unsent: Vec<u8>,
    written: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Connection {
    Open,
    Closed,
}

impl Process {
    /// `memory` is what a program may have on top of its start. The process gets nothing else of
    /// the node's.
    pub(super) fn start(
        program: &Path,
        code: &Code,
        start: &File,
        memory: u64,
    ) -> io::Result<Self> {
        let (node, worker) = UnixStream::pair()?;
        node.set_nonblocking(true)?;
        let child = Command::new(program)
            .arg(memory.to_string())
            .env_clear()
            .stdin(OwnedFd::from(worker))
            .stdout(code.file()?)
            .stderr(start.try_clone()?)
            .spawn()?;
        Ok(Self {
            clock: Clock::of(&child)?,
            child,
            node,
            received: Vec::new(),
            taken: 0,
            unsent: Vec::new(),
            written: 0,
        })
    }

    /// Sends as much of the frame as the connection takes now, and the rest with
    /// [`Self::exchange`]. Fails if the process has said more than it was asked, since it has to
    /// wait for this first.
    pub(super) fn send(&mut self, frame: Vec<u8>) -> io::Result<()> {
        if !self.unsent.is_empty() || !self.received.is_empty() {
            return Err(invalid("a worker that talks while it should wait"));
        }
        self.unsent = frame;
        self.written = 0;
        self.flush()
    }

    fn flush(&mut self) -> io::Result<()> {
        while self.written < self.unsent.len() {
            match self.node.write(&self.unsent[self.written..]) {
                Ok(written) => self.written += written,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        self.unsent = Vec::new();
        Ok(())
    }

    /// Moves bytes both ways, as far as that goes without waiting.
    pub(super) fn exchange(&mut self) -> io::Result<Connection> {
        self.flush()?;
        self.received.drain(..mem::take(&mut self.taken));
        let mut buffer = [0; 16 << 10];
        let most = self.received.len() + READ_AT_ONCE;
        while self.received.len() < most {
            match self.node.read(&mut buffer) {
                Ok(0) => return Ok(Connection::Closed),
                Ok(read) => self.received.extend(&buffer[..read]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Connection::Open)
    }

    /// Whether the process is there and has nothing to say.
    pub(super) fn is_quiet(&mut self) -> bool {
        matches!(self.exchange(), Ok(Connection::Open)) && self.received.is_empty()
    }

    pub(super) fn take_reply(&mut self, awaited: Awaited) -> io::Result<Option<Reply>> {
        let Some((reply, len)) = Reply::first(&self.received[self.taken..], awaited)? else {
            return Ok(None);
        };
        // To move the rest up each time would let a worker hold up the node with many small frames.
        self.taken += len;
        if self.taken == self.received.len() {
            self.taken = 0;
            self.received = Vec::new();
        }
        Ok(Some(reply))
    }

    pub(super) fn poll_fd(&self) -> PollFd<'_> {
        let mut flags = PollFlags::IN;
        flags.set(PollFlags::OUT, !self.unsent.is_empty());
        PollFd::new(&self.node, flags)
    }

    /// The processor time that the process has used since it started.
    pub(super) fn used(&self) -> io::Result<Duration> {
        self.clock.read()
    }

    /// From now on it gets no processor time, whatever it would like to do.
    ///
    /// On macOS it does. A process ends with the node only on Linux. Here it has to see that its
    /// connection closed, which one that is stopped never does.
    pub(super) fn pause(&self) -> io::Result<()> {
        if cfg!(target_os = "macos") {
            return Ok(());
        }
        Ok(kill_process(Pid::from_child(&self.child), Signal::STOP)?)
    }

    pub(super) fn resume(&self) -> io::Result<()> {
        Ok(kill_process(Pid::from_child(&self.child), Signal::CONT)?)
    }

    /// How it ended, if it has.
    pub(super) fn ended(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// The system takes a while to free its memory, so ask [`Self::ended`] later.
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

/// Counts a process's time from outside, where its code can't change it. The count of a process
/// that is running can be behind by a tick of the system's clock, a few milliseconds.
#[cfg(target_os = "linux")]
struct Clock(File);

#[cfg(target_os = "linux")]
impl Clock {
    fn of(child: &Child) -> io::Result<Self> {
        File::open(format!("/proc/{}/schedstat", child.id())).map(Self)
    }

    /// The file has the nanoseconds of the first thread, and a worker has no other.
    fn read(&self) -> io::Result<Duration> {
        use std::os::unix::fs::FileExt;

        let mut text = [0; 64];
        let len = self.0.read_at(&mut text, 0)?;
        str::from_utf8(&text[..len])
            .ok()
            .and_then(|text| text.split(' ').next()?.parse().ok())
            .map(Duration::from_nanos)
            .ok_or_else(|| invalid("no count of a process's time"))
    }
}

/// There is no safe way to ask macOS, where Colossal is only developed, so this is the time that
/// has passed.
#[cfg(not(target_os = "linux"))]
struct Clock(std::time::Instant);

#[cfg(not(target_os = "linux"))]
impl Clock {
    #[expect(clippy::unnecessary_wraps, reason = "it can fail on Linux")]
    fn of(_: &Child) -> io::Result<Self> {
        Ok(Self(std::time::Instant::now()))
    }

    #[expect(clippy::unnecessary_wraps, reason = "it can fail on Linux")]
    fn read(&self) -> io::Result<Duration> {
        Ok(self.0.elapsed())
    }
}

#[cfg(test)]
impl Process {
    /// A process of the system that never reads or writes, and the other end of its connection.
    pub(super) fn silent() -> (Self, UnixStream) {
        let (node, worker) = UnixStream::pair().unwrap();
        node.set_nonblocking(true).unwrap();
        let child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let process = Self {
            clock: Clock::of(&child).unwrap(),
            child,
            node,
            received: Vec::new(),
            taken: 0,
            unsent: Vec::new(),
            written: 0,
        };
        (process, worker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_come_one_by_one_and_leave_no_buffer() {
        let (mut process, mut worker) = Process::silent();
        let last = Reply::Read("b".to_owned());
        let half = last.encode();
        let (half, rest) = half.split_at(3);
        let first = Reply::Read("a".to_owned());
        worker.write_all(&first.encode()).unwrap();
        worker.write_all(half).unwrap();
        process.exchange().unwrap();
        assert_eq!(process.take_reply(Awaited::Run).unwrap(), Some(first));
        assert_eq!(process.take_reply(Awaited::Run).unwrap(), None);
        // It has to wait for this, and has said more.
        assert!(process.send(Vec::new()).is_err());

        worker.write_all(rest).unwrap();
        process.exchange().unwrap();
        assert_eq!(process.take_reply(Awaited::Run).unwrap(), Some(last));
        assert_eq!(process.received.capacity(), 0);
        assert!(process.is_quiet());
        assert!(process.send(Vec::new()).is_ok());
    }

    #[test]
    fn many_small_replies_take_little_time() {
        let (mut process, _worker) = Process::silent();
        let frame = Reply::Read(String::new()).encode();
        process.received = frame.repeat(200_000);
        let began = std::time::Instant::now();
        while process.take_reply(Awaited::Run).unwrap().is_some() {}
        // To move the rest each time would be 100 GB.
        assert!(began.elapsed() < Duration::from_secs(1));
    }
}
