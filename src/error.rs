//! One variant per thing a caller would do differently; the rest keep their source.

use std::io;

use crate::agent::{AgentId, CallId};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Send input to the serving leader instead.
    #[error("this node is not the serving leader")]
    NotServing,

    /// An earlier change failed part way. Reopen the node.
    #[error("the node stopped after an error; reopen it")]
    Stopped,

    #[error("agent {0} already exists")]
    AgentExists(AgentId),

    #[error("no agent {0}")]
    NoAgent(AgentId),

    /// Usually a late duplicate result. Safe to drop.
    #[error("agent {agent} is not waiting on call {call}")]
    NotWaiting { agent: AgentId, call: CallId },

    #[error("node {0} is not a member of its group")]
    NotMember(u64),

    #[error("the gateway has no endpoint {0:?}")]
    NoEndpoint(String),

    /// The agent's code is not deterministic, or has changed.
    #[error("agent {0}: replay diverged from the journal")]
    Diverged(AgentId),

    #[error("corrupt journal: {0}")]
    Corrupt(String),

    #[error("{0} are not supported yet")]
    Unsupported(&'static str),

    #[error(transparent)]
    Io(#[from] io::Error),

    #[error(transparent)]
    Raft(#[from] raft::Error),

    /// From compiling an agent, or a host fault while running it. Traps are not errors.
    #[error(transparent)]
    Wasm(Box<dyn std::error::Error + Send + Sync>),

    /// The call may still have run.
    #[error(transparent)]
    Http(#[from] ureq::Error),
}

impl From<wasmtime::Error> for Error {
    fn from(error: wasmtime::Error) -> Self {
        Self::Wasm(error.into_boxed_dyn_error())
    }
}
