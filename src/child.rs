//! A child process the node speaks to in frames over its stdin and stdout, without ever waiting on
//! it: the caller polls its pipes and moves bytes along when they are ready.
//!
//! A child says it is ready with an empty frame once it has locked itself down. Until then it runs
//! only our code, so starting one waits for that frame without a deadline.

use std::io::{self, Read, Write};
use std::iter;
use std::path::Path;
use std::process::{self, ChildStdin, ChildStdout, Command, Stdio};

use rustix::event::{PollFd, PollFlags};

use crate::record::{put_bytes, read_frame};
use crate::{Error, Result};

pub(crate) struct Child {
    process: process::Child,
    requests: ChildStdin,
    answers: ChildStdout,
    /// Frames the child hasn't taken yet.
    unsent: Vec<u8>,
    /// The start of a frame.
    received: Vec<u8>,
}

impl Child {
    /// Starts `command` with an empty environment, and waits until the child says it is ready.
    pub(crate) fn start(command: &mut Command) -> Result<Self> {
        let mut process = command
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut child = Self {
            requests: process.stdin.take().expect("stdin is piped"),
            answers: process.stdout.take().expect("stdout is piped"),
            process,
            unsent: Vec::new(),
            received: Vec::new(),
        };
        if read_frame(&mut child.answers, 0).is_err() {
            return Err(Error::Io(io::Error::other(format!(
                "{} did not start; its stderr says why",
                Path::new(command.get_program()).display()
            ))));
        }
        rustix::io::ioctl_fionbio(&child.requests, true)
            .and_then(|()| rustix::io::ioctl_fionbio(&child.answers, true))
            .map_err(io::Error::from)?;
        Ok(child)
    }

    pub(crate) fn send(&mut self, frame: &[u8]) {
        put_bytes(&mut self.unsent, frame);
    }

    pub(crate) fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        let writing = !self.unsent.is_empty();
        let requests = writing.then(|| PollFd::new(&self.requests, PollFlags::OUT));
        iter::once(PollFd::new(&self.answers, PollFlags::IN)).chain(requests)
    }

    /// Writes what the child takes now, and returns the whole frames it has said since. Fails if
    /// the child went away or said a frame over `max` bytes.
    pub(crate) fn exchange(&mut self, max: usize) -> Result<Vec<Vec<u8>>> {
        while !self.unsent.is_empty() {
            match self.requests.write(&self.unsent) {
                Ok(written) => {
                    self.unsent.drain(..written);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err.into()),
            }
        }
        let mut buffer = [0; 16 << 10];
        // A child that keeps talking is read again on the next call, once these frames are taken.
        while self.received.len() <= 8 + max {
            match self.answers.read(&mut buffer) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
                Ok(read) => self.received.extend(&buffer[..read]),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err.into()),
            }
        }
        let mut frames = Vec::new();
        let mut at = 0;
        while let Some((len, rest)) = self.received[at..].split_first_chunk() {
            let len = usize::try_from(u64::from_le_bytes(*len))
                .ok()
                .filter(|len| *len <= max)
                .ok_or_else(|| Error::Corrupt("child: frame too large".into()))?;
            let Some(frame) = rest.get(..len) else {
                break;
            };
            frames.push(frame.to_vec());
            at += 8 + len;
        }
        self.received.drain(..at);
        Ok(frames)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // Already gone if it died; nothing more to do either way.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
