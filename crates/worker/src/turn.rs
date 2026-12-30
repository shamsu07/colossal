//! What a worker is given: a turn, whose steps so far it runs again before the next one.

use colossal_core::{Digest, Seed, Time};
use sha2::{Digest as _, Sha256};

/// A turn as `colossal_core::Run` has it, with the events as the engine reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    /// The steps so far, with the hash of what each came to.
    pub past: Vec<(Input, Digest)>,
    pub next: Input,
}

/// What a step is given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub time: Time,
    pub seed: Seed,
    pub events: Vec<String>,
}

/// The hash of what a step came to: one text for each event that it was given.
pub fn digest(outcomes: &[String]) -> Digest {
    let mut hash = Sha256::new();
    for outcome in outcomes {
        hash.update((outcome.len() as u64).to_le_bytes());
        hash.update(outcome);
    }
    Digest(hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_tells_where_one_outcome_ends() {
        let one = ["ab".to_owned(), "c".to_owned()];
        let other = ["a".to_owned(), "bc".to_owned()];
        assert_ne!(digest(&one), digest(&other));
    }
}
