//! The threads that write for the TCP loop, which lends them what they write to.
//!
//! One takes the node's only journal for each group commit. Returning ownership after the sync also
//! covers rewrites that swap the inode. The other syncs stores and archives, which takes longer, so
//! that commits don't wait for it. In between it prepares the journal's next file a piece at a time,
//! so that neither a checkpoint nor an exit waits for all of it.

use std::io::{self, Read, Write as _};
use std::mem;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, Scope, ScopedJoinHandle};

use rustix::event::{PollFd, PollFlags};

use crate::journal::{Journal, Next, Write};
use crate::runtime::{Checkpoint, Install};
use crate::{Error, Partition, Result};

/// What one group writes in a batch.
pub(super) struct Group {
    pub(super) partition: Partition,
    pub(super) writes: Vec<Write>,
    pub(super) install: Option<Install>,
}

/// What must be durable before the journal may rely on it.
pub(super) enum Barrier {
    /// The group goes on, and trims its log once it has this back.
    Checkpoint(Partition, Checkpoint),
    /// The group's writes wait for its new store.
    Install(Group),
    /// The journal moves to this file once it is ready.
    Next(Next),
}

impl Barrier {
    pub(super) fn sync(&mut self) -> Result<()> {
        match self {
            Self::Checkpoint(_, checkpoint) => checkpoint.sync(),
            Self::Install(group) => group.install.as_mut().map_or(Ok(()), Install::prepare),
            Self::Next(next) => next.extend(),
        }
    }
}

/// Makes a batch durable. A group that installs a store must have prepared it.
pub(super) fn commit(
    batch: &mut [Group],
    journal: &mut Journal,
    sync: impl FnOnce(&mut Journal) -> Result<()>,
) -> Result<()> {
    let writes = batch.iter_mut();
    journal
        .write_batch(writes.map(|group| (group.partition.prefix, mem::take(&mut group.writes))))?;
    sync(journal)?;
    for install in batch.iter_mut().filter_map(|group| group.install.as_mut()) {
        install.activate()?;
    }
    Ok(())
}

pub(super) struct Writer {
    commits: Lane<(Box<Journal>, Vec<Group>)>,
    barriers: Lane<Barrier>,
}

impl Writer {
    /// Dropping the lanes stops their threads. Join even on a server error, so
    /// reopening the node cannot race a still-running write.
    pub(super) fn run<T>(
        sync: impl Fn(&mut Journal) -> Result<()> + Send,
        serve: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<T> {
        thread::scope(|scope| {
            let (commits, journal) = Lane::spawn(scope, "journal", move |job| {
                let (journal, batch): &mut (Box<Journal>, Vec<Group>) = job;
                commit(batch, journal, &sync)
            })?;
            let (barriers, barrier) = Lane::spawn(scope, "checkpoint", Barrier::sync)?;
            let result = serve(&Self { commits, barriers });
            journal.join().map_err(|_| Error::Stopped)?;
            barrier.join().map_err(|_| Error::Stopped)?;
            result
        })
    }

    pub(super) fn commit(&self, journal: Box<Journal>, batch: Vec<Group>) -> Result<()> {
        self.commits.submit((journal, batch))
    }

    pub(super) fn committed(&self) -> Result<Option<(Box<Journal>, Vec<Group>)>> {
        self.commits.completion()
    }

    pub(super) fn sync(&self, barrier: Barrier) -> Result<()> {
        self.barriers.submit(barrier)
    }

    pub(super) fn synced(&self) -> Result<Option<Barrier>> {
        self.barriers.completion()
    }

    pub(super) fn poll_fds(&self) -> [PollFd<'_>; 2] {
        [&self.commits.wake, &self.barriers.wake].map(|wake| PollFd::new(wake, PollFlags::IN))
    }
}

/// A thread that owns each job while it works on it, and hands it back.
struct Lane<T> {
    jobs: Sender<T>,
    completed: Receiver<Result<T>>,
    wake: UnixStream,
}

impl<T: Send> Lane<T> {
    fn spawn<'scope>(
        scope: &'scope Scope<'scope, '_>,
        name: &str,
        work: impl Fn(&mut T) -> Result<()> + Send + 'scope,
    ) -> Result<(Self, ScopedJoinHandle<'scope, ()>)>
    where
        T: 'scope,
    {
        let (jobs, queue) = channel::<T>();
        let (finish, completed) = channel();
        let (wake, mut notify) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        let thread = thread::Builder::new()
            .name(name.into())
            .spawn_scoped(scope, move || {
                for mut job in queue {
                    let result = work(&mut job).map(|()| job);
                    let failed = result.is_err();
                    // The result is visible before the pollable wakeup.
                    if finish.send(result).is_err() || notify.write_all(&[1]).is_err() || failed {
                        break;
                    }
                }
            })?;
        let lane = Self {
            jobs,
            completed,
            wake,
        };
        Ok((lane, thread))
    }

    fn submit(&self, job: T) -> Result<()> {
        self.jobs.send(job).map_err(|_| Error::Stopped)
    }

    fn completion(&self) -> Result<Option<T>> {
        loop {
            match (&self.wake).read(&mut [0]) {
                Ok(1) => {
                    return self
                        .completed
                        .try_recv()
                        .map_err(|_| Error::Stopped)?
                        .map(Some);
                }
                Ok(_) => return Err(Error::Stopped),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err.into()),
            }
        }
    }
}
