use std::io;

use colossal_core::RecordNumber;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// These aren't the bytes that were written. If a peer sent them, its copy is given up. If they
    /// are this node's own, it has to stop.
    #[error("damaged {0}")]
    Damaged(&'static str),

    /// A newer program wrote this. The reader stops, because whatever it skipped would be missing
    /// from its state.
    #[error("this program doesn't know {what} {number}")]
    Unknown { what: &'static str, number: u16 },

    /// The state belongs to another log, or the log lacks records that the state needs.
    #[error("the state through record {} doesn't fit the log", state.0)]
    WrongLog { state: RecordNumber },

    /// A read or write failed before, so what is in memory may be wrong. Open the store again.
    #[error("the store failed before")]
    Failed,

    #[error("the state's file: {0}")]
    Database(Box<redb::Error>),

    #[error(transparent)]
    Io(#[from] io::Error),
}

macro_rules! from_database {
    ($($error:ident)*) => {
        $(impl From<redb::$error> for Error {
            fn from(error: redb::$error) -> Self {
                Self::Database(Box::new(error.into()))
            }
        })*
    };
}

from_database! { CommitError DatabaseError StorageError TableError TransactionError }

/// For the core, which knows only that its rows failed.
impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Io(error) => error,
            Error::Damaged(_)
            | Error::Unknown { .. }
            | Error::WrongLog { .. }
            | Error::Failed
            | Error::Database(_) => Self::other(error),
        }
    }
}
