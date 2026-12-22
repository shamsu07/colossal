//! The threads that write for the TCP loop, which lends them what they write to.
//!
//! One takes the node's only journal for each group commit. Returning ownership after the sync also
//! covers rewrites that swap the inode. The other takes a compacting group's store and archive, whose
//! syncs are long, so that the other groups' commits don't wait for them.

use std::io::{self, Read, Write as _};
use std::mem;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, Scope, ScopedJoinHandle};

use rustix::event::{PollFd, PollFlags};

use crate::journal::{Journal, Write};
use crate::runtime::Checkpoint;
use crate::{Error, Partition, Result};

/// What one group writes in a batch.
pub(super) struct Group {
    pub(super) partition: Partition,
    pub(super) writes: Vec<Write>,
    pub(super) checkpoint: Option<Checkpoint>,
}

impl Group {
    /// Makes durable what the group's writes rely on. They may not reach the journal before.
    pub(super) fn prepare(&mut self) -> Result<()> {
        self.checkpoint.as_mut().map_or(Ok(()), Checkpoint::prepare)
    }
}

/// Makes the writes of prepared groups durable.
pub(super) fn commit(
    batch: &mut [Group],
    journal: &mut Journal,
    sync: impl FnOnce(&mut Journal) -> Result<()>,
) -> Result<()> {
    let writes = batch.iter_mut();
    journal
        .write_batch(writes.map(|group| (group.partition.prefix, mem::take(&mut group.writes))))?;
    sync(journal)?;
    for checkpoint in batch
        .iter_mut()
        .filter_map(|group| group.checkpoint.as_mut())
    {
        checkpoint.activate()?;
    }
    Ok(())
}

pub(super) struct Writer {
    commits: Lane<(Box<Journal>, Vec<Group>)>,
    checkpoints: Lane<Group>,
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
            let (checkpoints, checkpoint) = Lane::spawn(scope, "checkpoint", Group::prepare)?;
            let result = serve(&Self {
                commits,
                checkpoints,
            });
            journal.join().map_err(|_| Error::Stopped)?;
            checkpoint.join().map_err(|_| Error::Stopped)?;
            result
        })
    }

    pub(super) fn commit(&self, journal: Box<Journal>, batch: Vec<Group>) -> Result<()> {
        self.commits.submit((journal, batch))
    }

    pub(super) fn committed(&self) -> Result<Option<(Box<Journal>, Vec<Group>)>> {
        self.commits.completion()
    }

    pub(super) fn prepare(&self, group: Group) -> Result<()> {
        self.checkpoints.submit(group)
    }

    pub(super) fn prepared(&self) -> Result<Option<Group>> {
        self.checkpoints.completion()
    }

    pub(super) fn poll_fds(&self) -> [PollFd<'_>; 2] {
        [&self.commits.wake, &self.checkpoints.wake].map(|wake| PollFd::new(wake, PollFlags::IN))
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
