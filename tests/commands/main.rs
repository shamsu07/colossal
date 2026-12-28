//! The command line as people use it: its program, with real machines on real disks and sockets.
//!
//! The programs that a machine starts are those that `cargo test` has built for the whole workspace. If
//! only this package is tested, `cargo build --workspace` has to come before.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod help;
mod home;
mod keeping;
mod mistakes;
#[path = "../server/ports.rs"]
mod ports;
mod status;
