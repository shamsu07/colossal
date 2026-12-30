//! What the loop hears from other threads. Each word wakes it.

use std::io::{self, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use colossal_core::AgentRef;
use rustix::event::{PollFd, PollFlags};

use super::crew::{Done, Hand};
use super::handle::{Counter, NewProgram, Question};

pub(super) enum News {
    /// This hand has done its chore.
    Done(Hand, Done),
    Asked(Question),
    Program(NewProgram),
    Cluster(Counter),
    /// This machine is to end.
    Leave,
    /// People at this machine follow these agents.
    Follow(Vec<AgentRef>),
}

pub(super) struct Inbox {
    news: Receiver<News>,
    alarm: UnixStream,
}

/// The way into an [`Inbox`].
#[derive(Clone)]
pub(super) struct Post {
    news: Sender<News>,
    alarm: Arc<UnixStream>,
}

impl Inbox {
    pub(super) fn new() -> io::Result<(Self, Post)> {
        let (sender, receiver) = channel();
        let (inside, outside) = UnixStream::pair()?;
        inside.set_nonblocking(true)?;
        outside.set_nonblocking(true)?;
        let inbox = Self {
            news: receiver,
            alarm: inside,
        };
        let post = Post {
            news: sender,
            alarm: Arc::new(outside),
        };
        Ok((inbox, post))
    }

    pub(super) fn poll_fd(&self) -> PollFd<'_> {
        PollFd::new(&self.alarm, PollFlags::IN)
    }

    /// Everything that has come. The alarm is turned off first, so that what comes meanwhile sets it
    /// off again.
    pub(super) fn take(&self) -> Vec<News> {
        while (&self.alarm)
            .read(&mut [0; 256])
            .is_ok_and(|read| read == 256)
        {}
        self.news.try_iter().collect()
    }
}

impl Post {
    /// If the loop has ended, the news is dropped.
    pub(super) fn send(&self, news: News) {
        if self.news.send(news).is_ok() {
            // It fails if so many words wait that the loop is about to wake anyway.
            let _ = (&*self.alarm).write(&[1]);
        }
    }
}
