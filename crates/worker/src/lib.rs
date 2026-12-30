//! Runs customers' code, which we take for an attacker's, and so is whatever comes back from it.
//!
//! The code runs in processes of its own. Each is started for one boundary and one start, which is
//! the memory that a customer's program begins with, and locks itself down before it reads any of
//! it. It gets a whole turn, runs one step of it, and keeps nothing. The node's side is the
//! [`Pool`]: it shares the processors between the boundaries, ends what passes a limit, and never
//! waits.
//!
//! What a program is made of and how the engine is spoken to is in `engine/README.md`. The rig
//! there runs [`Program`]s without a worker, to look into them.

mod engine;
mod outcome;
mod pool;
mod program;
mod serve;
mod turn;
mod wait;
mod wire;

#[cfg(feature = "compiler")]
mod compile;

#[cfg(feature = "compiler")]
pub use compile::{Compiled, compile, compiler};
pub use engine::THREAD_STACK;
pub use outcome::{Asked, Content, Helper, Outcome, Ran, Request, Status};
pub use pool::{Crash, Done, End, Job, Limits, Pool, Probe, Setup, Start, Task, Ticket};
pub use program::{Machine, Outside, Program};
pub use serve::serve;
pub use turn::{Input, Turn, digest};
pub use wait::{Tag, Wait};
pub use wire::MAX_REQUEST;
