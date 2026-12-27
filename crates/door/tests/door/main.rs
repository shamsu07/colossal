//! The door with a node behind it: its own program, the desk that will be the node's half, and a
//! stand-in for the kernel.
#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod agents;
mod calls;
mod client;
mod cost;
mod desk;
mod docs;
mod live;
mod messages;
mod people;
mod problems;
mod script;
mod strangers;
mod tls;
mod town;
mod walls;
mod world;
