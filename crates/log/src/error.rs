use std::io;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// One variant per thing a caller would do differently; the rest keep their source.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An earlier write failed part way. Open the journal again.
    #[error("the journal stopped after an error; reopen it")]
    Stopped,

    #[error("for another partition")]
    WrongPartition,

    #[error("node {0} is not a member of its group")]
    NotMember(u64),

    #[error("corrupt {0}")]
    Corrupt(String),

    #[error("{0} are not supported yet")]
    Unsupported(&'static str),

    #[error(transparent)]
    Io(#[from] io::Error),

    #[error(transparent)]
    Raft(#[from] raft::Error),
}
