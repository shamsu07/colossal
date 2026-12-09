//! Colossal hosts many untrusted, stateful Wasm agents on a small replicated group of nodes.
//!
//! Each agent handles one event at a time. The steps from an event to its end form an invocation,
//! which may wait on external calls; the caller makes them, for example through a [`Gateway`], and
//! feeds the results back with [`Runtime::resume`].
//!
//! Every event and step is recorded in a journal that Raft replicates. The leader runs agents in
//! batches, proposing each batch as one log entry, and releases a batch's calls only once the
//! entry commits. Followers apply committed entries without running any code, so any up-to-date
//! node can take over.
//!
//! Agents' code runs in locked-down worker processes, one per tenant, which hold nothing of the
//! node's: not the journal, the network or credentials. A worker replays an invocation's earlier
//! steps on a fresh instance before running the next one.
//!
//! Agents are spread over [`Partition`]s, each held by a Raft group of its own. A message for an
//! agent in another partition leaves its sender's partition as [`Mail`] once it commits there.
//!
//! A [`Runtime`] leaves the network to its caller, which ticks the clock, may designate leaders,
//! and carries messages between nodes and mail between partitions. A [`Node`] is such a caller: a
//! process that holds a replica of every partition and talks to other nodes, and to [`Client`]s,
//! over TCP.

mod agent;
mod error;
mod gateway;
mod journal;
mod node;
mod partition;
mod record;
mod replica;
mod runtime;
#[cfg(test)]
mod testing;
mod worker;

pub use agent::{AgentId, Call, CallId, Handle, State, Template, TenantId};
pub use error::{Error, Result};
pub use gateway::Gateway;
pub use node::{Client, Cluster, Node, Reply, Request};
pub use partition::{Mail, Partition};
pub use raft::eraftpb::Message;
pub use record::RequestId;
pub use runtime::{Receipt, Runtime};
pub use worker::{lock_down, serve_worker};
