//! The pool with real workers, and an engine that does what an event says.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod bad;
mod cost;
mod javascript;
mod steps;
mod world;
