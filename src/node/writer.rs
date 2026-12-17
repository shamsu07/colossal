//! The TCP loop lends its only journal to a writer for one group commit.
//! Returning ownership after the sync also covers rewrites that swap the inode.

use std::io::{self, Read, Write as _};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread;

use rustix::event::{PollFd, PollFlags};

use crate::journal::{Journal, Write};
use crate::runtime::Checkpoint;
use crate::{Error, Partition, Result};

pub(super) type Checkpoints = Vec<(Partition, Checkpoint)>;
type Completion = (Box<Journal>, Result<Checkpoints>);

#[derive(Default)]
pub(super) struct Batch {
    pub(super) writes: Vec<(u64, Vec<Write>)>,
    pub(super) checkpoints: Checkpoints,
}

impl Batch {
    pub(super) fn commit(
        mut self,
        journal: &mut Journal,
        sync: impl FnOnce(&mut Journal) -> Result<()>,
    ) -> Result<Checkpoints> {
        for (_, checkpoint) in &mut self.checkpoints {
            checkpoint.prepare()?;
        }
        journal.write_batch(self.writes)?;
        sync(journal)?;
        for (_, checkpoint) in &mut self.checkpoints {
            checkpoint.activate()?;
        }
        Ok(self.checkpoints)
    }
}

pub(super) struct Writer {
    submit: SyncSender<(Box<Journal>, Batch)>,
    completed: Receiver<Completion>,
    wake: UnixStream,
}

impl Writer {
    /// Dropping the sender stops the writer. Join even on a server error, so
    /// reopening the node cannot race a still-running write.
    pub(super) fn run<T>(
        sync: impl Fn(&mut Journal) -> Result<()> + Send,
        serve: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<T> {
        let (submit, batches) = sync_channel::<(Box<Journal>, Batch)>(1);
        let (finish, completed) = sync_channel(1);
        let (wake, mut notify) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        thread::scope(|scope| {
            let writer =
                thread::Builder::new()
                    .name("journal".into())
                    .spawn_scoped(scope, move || {
                        for (mut journal, batch) in batches {
                            let result = batch.commit(&mut journal, &sync);
                            let failed = result.is_err();
                            // The result is visible before the pollable wakeup. Neither
                            // channel can fill with a second batch while we own the log.
                            if finish.send((journal, result)).is_err()
                                || notify.write_all(&[1]).is_err()
                                || failed
                            {
                                break;
                            }
                        }
                    })?;
            let result = serve(&Self {
                submit,
                completed,
                wake,
            });
            writer.join().map_err(|_| Error::Stopped)?;
            result
        })
    }

    pub(super) fn submit(&self, journal: Box<Journal>, batch: Batch) -> Result<()> {
        self.submit
            .try_send((journal, batch))
            .map_err(|_| Error::Stopped)
    }

    pub(super) fn poll_fd(&self) -> PollFd<'_> {
        PollFd::new(&self.wake, PollFlags::IN)
    }

    pub(super) fn completion(&self) -> Result<Option<Completion>> {
        loop {
            match (&self.wake).read(&mut [0]) {
                Ok(1) => {
                    return self
                        .completed
                        .try_recv()
                        .map(Some)
                        .map_err(|_| Error::Stopped);
                }
                Ok(_) => return Err(Error::Stopped),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err.into()),
            }
        }
    }
}
