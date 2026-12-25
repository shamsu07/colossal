//! The threads that write for the TCP loop, which lends them what they write to.
//!
//! A few take turns to write a batch each, so that an input that arrives during a sync waits for a
//! part of it, not for all of it and then for its own. Whichever finishes first, a batch counts as
//! durable once those before it are, since a crash loses what follows a lost one. A batch goes
//! alone, and takes the journal along, if the file has to grow or be rewritten for it, or if a new
//! store may take the live one's place only once the journal says so.
//!
//! Another syncs stores and archives, which takes longer, so that commits don't wait for it. In
//! between it prepares the journal's next file a piece at a time, so that neither a checkpoint nor
//! an exit waits for all of it.

use std::io::{self, Read, Write as _};
use std::mem;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, Scope, ScopedJoinHandle};
use std::time::Duration;

use colossal_log::{Append, Journal, Next, Write};
use rustix::event::{PollFd, PollFlags};

use crate::runtime::{Checkpoint, Install};
use crate::{Error, Partition, Result};

/// How many batches sync at once.
pub(super) const SYNCS: usize = 3;

/// How far apart syncs start. A drive that takes less than this gets one batch at a time, since
/// smaller ones would only cost it more, and a cloud disk isn't asked for more than the 3,000
/// writes a second that the usual ones allow.
pub(super) const STAGGER: Duration = Duration::from_micros(333);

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
            Self::Next(next) => Ok(next.extend()?),
        }
    }
}

/// Makes a batch durable. A group that installs a store must have prepared it.
pub(super) fn commit(batch: &mut [Group], journal: &mut Journal) -> Result<()> {
    journal.write_batch(take_writes(batch))?;
    journal.sync()?;
    for install in batch.iter_mut().filter_map(|group| group.install.as_mut()) {
        install.activate()?;
    }
    Ok(())
}

pub(super) fn take_writes(batch: &mut [Group]) -> impl Iterator<Item = (u64, Vec<Write>)> {
    let groups = batch.iter_mut();
    groups.map(|group| (group.partition.prefix, mem::take(&mut group.writes)))
}

/// How a batch reaches the disk.
pub(super) enum Work {
    Beside(Append),
    Alone(Box<Journal>),
}

pub(super) type Batch = (Work, Vec<Group>);

pub(super) fn persist((work, batch): &mut Batch) -> Result<()> {
    match work {
        Work::Beside(append) => Ok(append.write()?),
        Work::Alone(journal) => commit(batch, journal),
    }
}

pub(super) struct Writer {
    commits: Vec<Lane<Batch>>,
    barriers: Lane<Barrier>,
}

impl Writer {
    /// Dropping the lanes stops their threads. Join even on a server error, so
    /// reopening the node cannot race a still-running write.
    pub(super) fn run<T>(
        persist: impl Fn(&mut Batch) -> Result<()> + Sync,
        serve: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<T> {
        thread::scope(|scope| {
            let (barriers, barrier) = Lane::spawn(scope, "checkpoint", Barrier::sync)?;
            let mut threads = vec![barrier];
            let mut commits = Vec::new();
            for _ in 0..SYNCS {
                let (lane, thread) = Lane::spawn(scope, "journal", &persist)?;
                commits.push(lane);
                threads.push(thread);
            }
            let result = serve(&Self { commits, barriers });
            for thread in threads {
                thread.join().map_err(|_| Error::Stopped)?;
            }
            result
        })
    }

    /// Batch `number` goes to the thread that had batch `number - SYNCS`, which must be done.
    pub(super) fn commit(&self, number: usize, batch: Batch) -> Result<()> {
        self.commits[number % SYNCS].submit(batch)
    }

    pub(super) fn committed(&self, number: usize) -> Result<Option<Batch>> {
        self.commits[number % SYNCS].completion()
    }

    pub(super) fn sync(&self, barrier: Barrier) -> Result<()> {
        self.barriers.submit(barrier)
    }

    pub(super) fn synced(&self) -> Result<Option<Barrier>> {
        self.barriers.completion()
    }

    /// Wakes the caller for batch `oldest`, and not for those after it, which can't count yet.
    pub(super) fn poll_fds(&self, oldest: usize) -> [PollFd<'_>; 2] {
        let commits = &self.commits[oldest % SYNCS];
        [&commits.wake, &self.barriers.wake].map(|wake| PollFd::new(wake, PollFlags::IN))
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
