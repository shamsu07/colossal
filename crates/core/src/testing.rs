//! What the tests of this crate share with those of the crates around it: a provider and agents
//! that are made up, and the rules, to be checked from outside.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]
#![expect(
    clippy::missing_panics_doc,
    reason = "a check that fails is a test that fails"
)]

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::{Key, Row};

mod history;
mod invariants;
mod programs;
mod provider;
mod requests;
pub mod scripts;
mod stranger;
mod tree;

pub use history::{History, check_named_state};
pub use invariants::{check, levels};
pub use provider::{Deed, Entry, Provider};
pub use stranger::{ADDRESSES, Dice, stranger};

/// All rows, in memory.
pub type State = BTreeMap<Key, Row>;

pub fn hash(it: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    it.hash(&mut hasher);
    hasher.finish()
}
