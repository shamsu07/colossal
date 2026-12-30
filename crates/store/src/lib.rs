//! The core's rows on disk (`docs/design/kernel.md`, 3.3), and the bytes of rows and records. The
//! log is the only thing that is written before "saved" is said: this state follows it, and after a
//! crash the log's records are applied again from the last checkpoint on.
//!
//! What a node does with it:
//!
//! 1. Open the log first, then [`Store::open`] with what the log still holds. Apply every committed
//!    record after [`Store::applied`], each read with [`decode_record`] once those before it are
//!    applied.
//! 2. [`Store::apply`] a record once it is committed and in this node's own log on disk. Anything
//!    that only reads gets [`Store::rows`].
//! 3. When [`Store::room`] is low, or enough time has passed, take a [`Store::checkpoint`],
//!    [`Checkpoint::write`] it on another thread, and give the result to [`Store::finish`]. While
//!    there is no room, apply nothing.
//! 4. Trim the log through [`Store::saved`], and never further.
//! 5. To a follower that needs records which were trimmed, send the pieces of [`Store::copy`], and
//!    keep the log after [`Outgoing::record`] until it has caught up.
//! 6. As that follower, give the pieces to [`Store::receive`]. Once they are [`Received::Whole`],
//!    write in the log that it starts after that record, sync it, and then [`Store::replace`].
//! 7. To look at files that must not change, such as a backup, use [`Store::open_checked`].
//! 8. After any error but a refusal or a peer's bad piece, stop and open everything again.

mod against;
mod copy;
mod database;
mod disk;
mod envelope;
mod error;
#[cfg(feature = "faults")]
pub mod faults;
#[cfg(test)]
mod formats;
mod gaps;
mod key;
mod layers;
mod partition;
mod record;
mod squeeze;
mod store;
mod unchanged;

pub use copy::{Incoming, Outgoing, Received, Whole};
pub use database::Sums;
pub use disk::{copy_files, is_file};
pub use error::{Error, Result};
pub use partition::{OwnerCount, Partition};
pub use record::{Stamp, decode_record, encode_record, is_record};
pub use store::{Checkpoint, Log, Memory, Room, Store, Unused, Written};
