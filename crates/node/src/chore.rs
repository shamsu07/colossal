//! Work that waits for a disk, for the caller to run on another thread.

use std::fmt;
use std::sync::Arc;

use colossal_log::{Append, Archive, Covered, Journal, Next, Write};
use colossal_store::{Checkpoint, Incoming, Outgoing, Received, Written};
use raft::eraftpb::Entry;

use crate::Result;

/// A chore can run beside every other one that the node hands out meanwhile.
pub struct Chore(pub(crate) Kind);

pub(crate) enum Kind {
    /// Makes a batch of the log durable.
    Append(u64, Append),
    /// The same for a batch that takes the whole journal, since its file has to grow or be written
    /// anew.
    Rewrite(u64, Box<Journal>, Vec<Write>),
    /// Prepares a part of the journal's next file.
    Extend(Next),
    /// Archives the log through a checkpoint, and writes it.
    Checkpoint(Checkpoint, Archive, Covered),
    /// Deletes so many bytes of the archive, from its oldest entry on.
    Shrink(Archive, u64),
    /// Frees memory, which can take longer than the node may stand still.
    Free(Written, Vec<Arc<Vec<Entry>>>),
    /// Reads the next piece of the copy with this number.
    Read(u64, Box<Outgoing>),
    /// Writes a piece of another machine's copy.
    Take(Box<Incoming>, Vec<u8>),
}

/// What came of a chore, for [`Node::did`](crate::Node::did).
pub struct Done(pub(crate) Result<Outcome>);

pub(crate) enum Outcome {
    Appended(u64, Append),
    Rewritten(u64, Box<Journal>),
    Extended(Next),
    Checkpointed(Written, Archive, Covered),
    Shrunk(Archive),
    Freed,
    /// None if there are no more pieces.
    Read(u64, Option<(Box<Outgoing>, Vec<u8>)>),
    /// The piece may be bad, which is only the sender's fault.
    Took(colossal_store::Result<Received>),
}

impl Chore {
    /// Takes as long as the disk does.
    pub fn run(self) -> Done {
        Done(self.0.run())
    }
}

impl Kind {
    fn run(self) -> Result<Outcome> {
        Ok(match self {
            Self::Append(number, mut append) => {
                append.write()?;
                Outcome::Appended(number, append)
            }
            Self::Rewrite(number, mut journal, writes) => {
                journal.write(crate::log::GROUP, writes)?;
                journal.sync()?;
                Outcome::Rewritten(number, journal)
            }
            Self::Extend(mut next) => {
                next.extend()?;
                Outcome::Extended(next)
            }
            Self::Checkpoint(checkpoint, mut archive, covered) => {
                archive.append(&covered.entries)?;
                Outcome::Checkpointed(checkpoint.write()?, archive, covered)
            }
            Self::Shrink(mut archive, bytes) => {
                archive.shrink(bytes)?;
                Outcome::Shrunk(archive)
            }
            Self::Free(written, entries) => {
                drop((written, entries));
                Outcome::Freed
            }
            Self::Read(number, mut outgoing) => {
                let piece = outgoing.next().transpose()?;
                Outcome::Read(number, piece.map(|piece| (outgoing, piece)))
            }
            Self::Take(incoming, piece) => Outcome::Took(incoming.take(&piece)),
        })
    }

    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Append(..) => "Append",
            Self::Rewrite(..) => "Rewrite",
            Self::Extend(_) => "Extend",
            Self::Checkpoint(..) => "Checkpoint",
            Self::Shrink(..) => "Shrink",
            Self::Free(..) => "Free",
            Self::Read(..) => "Read",
            Self::Take(..) => "Take",
        }
    }
}

impl fmt::Debug for Chore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0.name())
    }
}

impl fmt::Debug for Done {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let outcome = self.0.as_ref().map(|_| "done");
        formatter.debug_tuple("Done").field(&outcome).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chores_can_go_to_other_threads() {
        fn is_send<T: Send>() {}
        is_send::<Chore>();
        is_send::<Done>();
    }
}
