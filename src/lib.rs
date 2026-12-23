//! Colossal hosts many untrusted, stateful Wasm agents on a small replicated group of nodes.
//!
//! Each agent handles one event at a time. The steps from an event to its end form an invocation,
//! which may wait on external calls; the caller makes them, for example through [`Gateways`], and
//! feeds the results back with [`Runtime::resume`].
//!
//! Every event and step is recorded in a journal that Raft replicates. The leader hands agents'
//! steps out as [`Job`]s, journals the [`Answer`]s in batches of one log entry each, and releases a
//! batch's calls only once the entry commits. Followers apply committed entries without running
//! any code, so any up-to-date node can take over.
//!
//! Agents' code runs in locked-down worker processes, each tenant's in its own, which hold nothing
//! of the node's: not the journal, the network or credentials. A worker replays an invocation's
//! earlier steps on a fresh instance before running the next one. At most one step per core runs
//! at once, and the cores are shared fairly between tenants. A tenant whose input piles up faster
//! than its share runs is refused more with [`Error::Busy`], and messages other agents send it wait
//! for room or bounce back to them, while call results still go in. External calls go out from a gateway
//! process per tenant, which holds that tenant's credentials and nothing else.
//!
//! Agents are spread over [`Partition`]s, each held by a Raft group of its own. A message for an
//! agent in another partition leaves its sender's partition as [`Mail`] once it commits there.
//!
//! A [`Runtime`] leaves workers and the network to its caller, which runs steps in [`Workers`],
//! ticks the clock, may designate leaders, and carries messages between nodes and mail between
//! partitions. A [`Node`] is such a caller: a process that holds a replica of every partition and
//! talks to other nodes, and to [`Client`]s, over TCP.
//!
//! [`replay`] checks the journal and its archive offline. A replica that installed a peer
//! snapshot can have a gap, and one that deleted its oldest history has nothing to replay. Check the
//! reported gap, committed index and last index before treating matching steps as evidence for a
//! whole run.

mod agent;
mod child;
mod error;
mod gateway;
mod journal;
mod maintenance;
mod node;
mod partition;
mod record;
mod replica;
mod runtime;
mod sandbox;
mod store;
#[cfg(test)]
mod testing;
mod worker;

pub use agent::{AgentId, Answer, Call, CallId, Handle, Job, Response, State, Template, TenantId};
pub use error::{Error, Result};
pub use gateway::{Gateways, Preview, serve_gateway};
pub use maintenance::{backup, restore};
pub use node::{ClaimedCall, Client, Cluster, Node, Reply, Request};
pub use partition::{Letter, Mail, Partition};
pub use raft::eraftpb::Message;
pub use record::RequestId;
pub use runtime::{Divergence, Receipt, Replay, Runtime, Settlement, replay};
pub use sandbox::{Sandbox, lock_down};
pub use worker::{Workers, serve_worker};
