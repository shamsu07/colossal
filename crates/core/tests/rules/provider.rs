//! A made-up provider with a ledger of its own, which nothing in the kernel can see.

use std::collections::BTreeMap;

use colossal_core::{Attempt, BoundaryId, Evidence, Millis, Money, Sending, Terms};

/// What the provider does with an attempt that reaches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Deed {
    /// Acts, charges and answers.
    Answers,
    /// Says that it did nothing.
    Declines { charges: bool },
    /// Doesn't answer, whatever it did.
    Vanishes { acts: bool, charges: bool },
}

impl Deed {
    pub(crate) const FAULTS: [Self; 6] = [
        Self::Declines { charges: false },
        Self::Declines { charges: true },
        Self::Vanishes {
            acts: false,
            charges: false,
        },
        Self::Vanishes {
            acts: false,
            charges: true,
        },
        Self::Vanishes {
            acts: true,
            charges: false,
        },
        Self::Vanishes {
            acts: true,
            charges: true,
        },
    ];
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Provider {
    pub(crate) ledger: BTreeMap<Attempt, Entry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Entry {
    pub(crate) boundary: BoundaryId,
    pub(crate) acted: bool,
    pub(crate) charged: Money,
}

pub(crate) const ANSWER: &[u8] = b"done";

impl Provider {
    /// Takes in an attempt and returns what its gateway learns.
    pub(crate) fn submit(
        &mut self,
        attempt: Attempt,
        boundary: BoundaryId,
        terms: Terms,
        deed: Deed,
    ) -> Evidence {
        let before = self
            .ledger
            .keys()
            .filter(|other| other.call == attempt.call)
            .count();
        assert!(
            before == 0 || terms.sending != Sending::Once,
            "{attempt:?} is a second submission of a `once` call"
        );
        let (acted, charged) = match deed {
            Deed::Answers => (true, true),
            Deed::Declines { charges } => (false, charges),
            Deed::Vanishes { acts, charges } => (acts, charges),
        };
        let charged = if charged { terms.worst } else { Money::ZERO };
        let entry = Entry {
            boundary,
            acted,
            charged,
        };
        let twice = self.ledger.insert(attempt, entry);
        assert_eq!(twice, None, "{attempt:?} was sent twice");
        match deed {
            Deed::Answers => Evidence::Answered {
                answer: ANSWER.to_vec(),
                cost: charged,
            },
            Deed::Declines { .. } => Evidence::Failed {
                cost: charged,
                pause: Millis(0),
            },
            Deed::Vanishes { .. } => Evidence::Lost,
        }
    }

    /// What a look-up finds about a `once` call that nobody can send any more.
    pub(crate) fn look_up(&self, attempt: Attempt) -> Evidence {
        match self.ledger.get(&attempt) {
            Some(entry) if entry.acted => Evidence::Answered {
                answer: ANSWER.to_vec(),
                cost: entry.charged,
            },
            entry => Evidence::NotDone {
                cost: entry.map_or(Money::ZERO, |entry| entry.charged),
            },
        }
    }
}
