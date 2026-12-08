//! Colossal hosts many untrusted, stateful Wasm agents on a small replicated group of nodes.
//!
//! Each agent handles one event at a time. The steps from an event to its end form an invocation,
//! which may wait on external calls; the caller makes them, for example through a [`Gateway`], and
//! feeds the results back with [`Runtime::resume`].
//!
//! Every event and step is recorded in a journal that Raft replicates. The leader runs agents in
//! batches, proposing each batch as one log entry, and releases a batch's calls only once the
//! entry commits. Followers apply committed entries without running any code, so any up-to-date
//! node can take over. An agent's live instance is a cache, rebuilt by replay after eviction.
//!
//! The caller is the controller: it decides who campaigns, ticks the clock, and carries messages
//! between nodes.

mod agent;
mod error;
mod gateway;
mod journal;
mod record;
mod replica;
mod runtime;
#[cfg(test)]
mod testing;

pub use agent::{AgentId, Call, CallId, Handle, State, Template};
pub use error::{Error, Result};
pub use gateway::Gateway;
pub use raft::eraftpb::Message;
pub use runtime::Runtime;
