//! One variant per thing a caller would do differently; the rest keep their source.

use std::io;

use crate::agent::{AgentId, CallId};
use crate::record::RequestId;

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

    #[error("agent {0} has a different tenant, module or execution profile in the journal")]
    Revision(AgentId),

    #[error("no agent {0}")]
    NoAgent(AgentId),

    /// The request reached the cluster but no answer came back, so it may or may not take effect.
    /// [`Client::send`](crate::Client::send) has already sent it again under the same request id
    /// until it gave up, so look before sending it again. Of a call to a once endpoint (see
    /// [`Gateways::add_once_endpoints`](crate::Gateways::add_once_endpoints)), the provider may or
    /// may not have acted.
    #[error("the request may or may not have taken effect")]
    OutcomeUnknown,

    /// The agent's tenant has as much input waiting on its partition as it may. Send it again
    /// later, under the same request id.
    #[error("too much input is waiting; send it again later")]
    Busy,

    /// The request id was taken before with another event. Send this one under a new id.
    #[error("request {0} was taken before with another event")]
    RequestReused(RequestId),

    /// A node refused a client's request, and says why.
    #[error("the cluster refused: {0}")]
    Refused(String),

    /// Send it to the partition it names, or that holds its agent, instead.
    #[error("for another partition")]
    WrongPartition,

    /// Usually a late duplicate result. Safe to drop.
    #[error("agent {agent} is not waiting on call {call}")]
    NotWaiting { agent: AgentId, call: CallId },

    #[error("node {0} is not a member of its group")]
    NotMember(u64),

    #[error("corrupt {0}")]
    Corrupt(String),

    #[error("worker for agent {0} could not reproduce a committed step")]
    Diverged(AgentId),

    /// No step was accepted. Reopen with a healthy worker and the pinned module.
    #[error("worker for agent {agent}: {reason}")]
    Worker {
        agent: AgentId,
        reason: &'static str,
    },

    #[error("{0} are not supported yet")]
    Unsupported(&'static str),

    #[error(transparent)]
    Io(#[from] io::Error),

    #[error(transparent)]
    Raft(#[from] raft::Error),

    #[error(transparent)]
    Store(#[from] redb::Error),

    /// An external call failed, for the reason its gateway gives. It may still have run.
    #[error("the call failed: {0}")]
    CallFailed(String),
}

impl From<colossal_log::Error> for Error {
    fn from(error: colossal_log::Error) -> Self {
        use colossal_log::Error as Log;

        match error {
            Log::Stopped => Self::Stopped,
            Log::WrongPartition => Self::WrongPartition,
            Log::NotMember(node) => Self::NotMember(node),
            Log::Corrupt(what) => Self::Corrupt(what),
            Log::Unsupported(what) => Self::Unsupported(what),
            Log::Io(error) => Self::Io(error),
            Log::Raft(error) => Self::Raft(error),
        }
    }
}
