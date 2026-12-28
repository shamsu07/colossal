use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Whatever ends a server. Nothing is lost if it is opened again.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Node(#[from] colossal_node::Error),

    /// A certificate or a key can't be used.
    #[error("{}: {why}", file.display())]
    Key { file: PathBuf, why: String },

    /// Two servers would destroy each other's data.
    #[error("another server runs with {}", directory.display())]
    InUse { directory: PathBuf },

    #[error("nobody can listen at {address}: {source}")]
    Listen {
        address: SocketAddr,
        source: io::Error,
    },

    #[error("the system: {0}")]
    Io(#[from] io::Error),
}
