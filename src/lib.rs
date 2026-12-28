//! Colossal runs very many agents that nobody has to trust, on one machine or on three that all keep
//! the same.
//!
//! [`server`] is such a machine, with its sockets, disks and clock. What it decides is in the crates
//! beside this one, and the program that people type is in `src/bin`.

pub mod server;
