//! One machine's part of a cluster: its copy of the log, its state, and, while it leads, everything
//! that is under way (`kernel.md`, 3.4).
//!
//! It has no sockets, threads, clock or randomness of its own. Its caller tells a [`Node`] what
//! happened and takes out what there is to do. The caller runs the jobs on workers and the calls
//! through gateways, and knows no rules of its own.
//!
//! That nothing is lost and nothing happens twice rests on these rules:
//!
//! 1. A record is one entry of the log, and its number is the entry's index.
//! 2. Nothing leaves before its cause is on this machine's disk and applied here: no job, no call
//!    and no answer.
//! 3. A leader's work begins when the first entry of its own term is applied. What it finds then
//!    may have been done by another. What comes of later records is its own to do.
//! 4. A `repeat` or `keyed` call that it finds is lost at once, and goes out again with new money.
//!    A leader that loses its lead stops these calls.
//! 5. A `once` call goes out from the gateway that its applied claim names, when that gateway's
//!    machine applies the claim, whether or not it still leads. That machine tells every new leader
//!    what became of the call. The attempt is lost only when the machine says that the gateway is
//!    gone. As long as it is silent, nobody knows, and the wait's deadline tells the agent so.
//! 6. An agent has at most one job out, and one record comes of it. If that is refused, the leader
//!    looks again at what the agent needs. A job that crashed or diverged holds the agent. One that
//!    wasn't run comes again after a pause.
//! 7. One time counts, the earliest at which something is due. A tick is proposed then, and again
//!    as long as more is due.
//! 8. Who submits a record hears once what came of it when it is applied, or has to ask again when
//!    the lead is lost first. Any machine takes questions and passes them on to the leader. A read
//!    waits for a round of the majority.
//!    The network may repeat a question on its way there. It is accepted once all the same, since it
//!    is a request with an id. But after a refusal, a late copy of it may still be accepted.
//! 9. What the leader's own work proposes is never turned away. New work from outside is, as long
//!    as too much is under way.
//! 10. Any error of the log or the state stops the node, which then has to be opened again.
//! 11. A machine that begins with an empty directory may have forgotten what it promised. It takes no
//!     part in elections until it has all that the others have.

mod action;
mod askers;
mod chore;
mod claimed;
mod copies;
mod error;
#[cfg(feature = "faults")]
mod faults;
mod fitness;
mod ids;
mod kept;
mod lead;
mod log;
mod message;
mod newcomer;
mod node;
mod past;
mod rows;
mod state;
mod submission;
mod work;

pub use colossal_store::Unused;

pub use action::{Action, Answer, Errand, Job, JobId, Ran};
pub use chore::{Chore, Done};
pub use error::{Error, Result};
pub use fitness::Fitness;
pub use ids::{Asker, NodeId};
pub use kept::{Kept, back_up, is_backup, restore};
pub use message::{Message, Unreadable};
pub use newcomer::{Waiting, is_new};
pub use node::{Config, Node};
pub use past::{go_through, last_record};
pub use submission::Submission;
