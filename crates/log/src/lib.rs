//! The logs that a node keeps with others: Raft, and the one file that holds them all. It knows
//! nothing of agents, nor what an entry holds.
//!
//! A [`Replica`] is one node's share of one log. It does no I/O: what it wants written goes to the
//! [`Journal`] as [`Write`]s, with those of the node's other logs, and what it wants sent goes to
//! the caller.

mod error;
#[cfg(feature = "faults")]
pub mod faults;
mod journal;
mod replica;

pub use error::{Error, Result};
pub use journal::{
    Append, Archive, History, Inspection, Journal, JournalSample, Mark, Next, Saved, Stopped,
    Write, archive, history,
};
pub use replica::{Covered, Filled, Replica};
