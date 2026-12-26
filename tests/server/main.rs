//! Servers as programs of their own, on real disks and sockets, which die at any moment.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod agreement;
#[path = "../../src/server/testing.rs"]
mod keys;
mod machine;
mod machines;
mod people;
mod wire;
