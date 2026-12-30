//! The rules, proven from outside: small worlds in which everything goes wrong in every order, long
//! ones in which it goes wrong at random, and a test for each rule that needs a world of its own.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod asking;
mod boundaries;
mod budgets;
mod by_hand;
mod calls;
mod cost;
mod doors;
mod explore;
mod extremes;
mod handing;
mod limits;
mod mail;
mod moves;
mod names;
mod pace;
mod people;
mod programs;
mod random;
mod reads;
mod rebuilds;
mod replies;
mod restored;
mod scripts;
mod state;
mod tool_keys;
mod tools;
mod tree;
mod trees;
mod turns;
mod world;
