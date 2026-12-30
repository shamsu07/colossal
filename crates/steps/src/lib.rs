//! Runs agents' steps (`docs/design/kernel.md`, 3.1): what the core gives a step becomes what the
//! engine reads, a worker runs it, and what the program asked for becomes the core's record.
//!
//! [`Steps`] is all of it. It has no sockets, log or threads. Its caller gives it jobs, runs its
//! [`Chore`]s, and hears what is done.

mod names;
mod prices;
mod programs;
mod record;
mod state;
mod steps;
#[cfg(feature = "testing")]
pub mod testing;
mod text;

pub use prices::{PRICE_LIST, has_known_prices};
pub use programs::{Chore, Did, Fault, Workshop};
pub use steps::{Done, Log, Prepared, Steps, Ticket};
