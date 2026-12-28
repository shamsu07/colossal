use std::io;

use colossal_core::RecordNumber;

use crate::ids::NodeId;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Whatever fails here stops the node, since what is in memory may no longer be what is on disk. It
/// has to be opened again.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// It failed before.
    #[error("the node stopped after an error; open it again")]
    Stopped,

    #[error("machine {} can't be one of this cluster's machines", .0.0)]
    NotMember(NodeId),

    /// It would pass on what it lacks.
    #[error("the machine is still being filled by the others")]
    NotWhole,

    /// No machine ever ran with this directory, or nothing happened while one did.
    #[error("there is nothing in it")]
    Blank,

    /// It lacks the journal, or the note of what was copied.
    #[error("it isn't whole, or `colossal backup` didn't make it")]
    NoBackup,

    /// A file is shorter than it was, or missing.
    #[error("it isn't as it was made, and ends with record {}", .0.0)]
    CutShort(RecordNumber),

    /// It isn't empty, and nobody but a person may say that what is there can go.
    #[error("there is something in the directory already")]
    Occupied,

    #[error("the log: {0}")]
    Log(#[from] colossal_log::Error),

    #[error("the state: {0}")]
    Store(#[from] colossal_store::Error),

    #[error("the state can't be used: {0}")]
    Rows(#[from] io::Error),
}
