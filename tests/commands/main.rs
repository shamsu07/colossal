//! The command line as people use it: its program, with real machines on real disks and sockets.
//!
//! The programs that a machine starts are those that `cargo test` has built for the whole workspace. If
//! only this package is tested, `cargo build --workspace` has to come before.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod apply;
mod checking;
mod dev;
mod harmless;
mod help;
mod home;
mod keeping;
mod leave;
mod libraries;
mod logs;
mod mistakes;
mod pausing;
#[path = "../server/ports.rs"]
mod ports;
mod programs;
#[path = "../server/http/providers.rs"]
mod providers;
mod replaying;
mod restoring;
#[path = "../server/http/script.rs"]
mod script;
mod send;
mod start;
mod status;
mod stuck;
mod terminal;
