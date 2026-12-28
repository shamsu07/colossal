//! The state of a cluster that is gone goes on in a new one, from a copy.
//!
//! Nobody here knows what the old cluster did after the copy was made. So everything stands still until
//! a person resumes the outermost boundary.

use std::io;

use crate::boundary::Life;
use crate::changes::Changes;
use crate::error::Result;
use crate::ids::{Attempt, BoundaryId, Digest, Name};
use crate::task::{Task, tasks};

impl Changes<'_> {
    /// The first person gets a new key, since the old one may be gone with the cluster.
    pub(super) fn restore(&mut self, name: Name, key: Digest) -> Result<()> {
        if self.boundary(BoundaryId::OUTERMOST)?.life == Life::Running {
            self.pause_boundary(BoundaryId::OUTERMOST)?;
        }
        self.put_first_person(name, key)?;
        let out = tasks(self).filter_map(|task| match task {
            Ok(Task::Claim(attempt) | Task::Send(attempt) | Task::Stop(attempt)) => {
                Some(Ok(attempt))
            }
            Ok(Task::Step(_) | Task::Wake(..)) => None,
            Err(error) => Some(Err(error)),
        });
        let out: Vec<Attempt> = out.collect::<io::Result<_>>()?;
        for attempt in out {
            self.doubt(attempt.call)?;
        }
        Ok(())
    }
}
