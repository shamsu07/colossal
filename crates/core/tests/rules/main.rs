//! The rules, proven from outside: small worlds in which everything goes wrong in every order, long
//! ones in which it goes wrong at random, and a test for each rule that needs a world of its own.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod boundaries;
mod by_hand;
mod calls;
mod cost;
mod explore;
mod history;
mod invariants;
mod limits;
mod mail;
mod moves;
mod provider;
mod random;
mod scripts;
mod state;
mod stranger;
mod turns;
mod world;
