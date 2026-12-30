//! The door's own program, with a node behind it that answers whatever it is asked. `tests/server` in
//! the main crate has it with a real one.
#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod bench;
mod client;
mod cost;
mod strangers;
mod tls;
