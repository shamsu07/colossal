//! The core's own tests on the state on disk: the same worlds, with crashes and copies in between.
//! Beside them, power cuts at every point.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod bounded;
mod checked;
mod node;
mod packing;
mod power;
mod state;
mod store;

#[path = "../../../core/tests/rules/asking.rs"]
mod asking;
#[path = "../../../core/tests/rules/boundaries.rs"]
mod boundaries;
#[path = "../../../core/tests/rules/budgets.rs"]
mod budgets;
#[path = "../../../core/tests/rules/by_hand.rs"]
mod by_hand;
#[path = "../../../core/tests/rules/calls.rs"]
mod calls;
#[path = "../../../core/tests/rules/cost.rs"]
mod cost;
#[path = "../../../core/tests/rules/doors.rs"]
mod doors;
#[path = "../../../core/tests/rules/explore.rs"]
mod explore;
#[path = "../../../core/tests/rules/handing.rs"]
mod handing;
#[path = "../../../core/tests/rules/limits.rs"]
mod limits;
#[path = "../../../core/tests/rules/mail.rs"]
mod mail;
#[path = "../../../core/tests/rules/moves.rs"]
mod moves;
#[path = "../../../core/tests/rules/names.rs"]
mod names;
#[path = "../../../core/tests/rules/pace.rs"]
mod pace;
#[path = "../../../core/tests/rules/people.rs"]
mod people;
#[path = "../../../core/tests/rules/programs.rs"]
mod programs;
#[path = "../../../core/tests/rules/random.rs"]
mod random;
#[path = "../../../core/tests/rules/reads.rs"]
mod reads;
#[path = "../../../core/tests/rules/rebuilds.rs"]
mod rebuilds;
#[path = "../../../core/tests/rules/replies.rs"]
mod replies;
#[path = "../../../core/tests/rules/restored.rs"]
mod restored;
#[path = "../../../core/tests/rules/scripts.rs"]
mod scripts;
#[path = "../../../core/tests/rules/tool_keys.rs"]
mod tool_keys;
#[path = "../../../core/tests/rules/tools.rs"]
mod tools;
#[path = "../../../core/tests/rules/tree.rs"]
mod tree;
#[path = "../../../core/tests/rules/trees.rs"]
mod trees;
#[path = "../../../core/tests/rules/turns.rs"]
mod turns;
#[path = "../../../core/tests/rules/world.rs"]
mod world;
