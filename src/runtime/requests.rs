//! The keyed inputs and grants a partition took lately, so that a retry takes effect once.
//!
//! Replicas must remember the same ones, so each one taken here is also in the journal.

use std::collections::{HashMap, VecDeque};

use sha2::{Digest, Sha256};

use crate::agent::{AgentId, Handle};
use crate::record::RequestId;

/// Number of keyed inputs and grants in each partition's shared retry window.
const WINDOW: usize = 100_000;

/// The partition's last `WINDOW` requests. Every replica forgets them in the same order.
#[derive(Default)]
pub(super) struct Requests {
    /// Oldest first, so that a snapshot takes one pass.
    pub(super) recent: VecDeque<Request>,
    /// Where each request is in `recent`, counting those already forgotten.
    places: HashMap<RequestId, usize>,
    forgotten: usize,
}

pub(super) struct Request {
    pub(super) id: RequestId,
    /// Of what the request carried, to catch an id reused for another.
    pub(super) digest: [u8; 32],
    /// What a grant returned.
    pub(super) handle: Option<Handle>,
}

impl Requests {
    pub(super) fn get(&self, id: RequestId) -> Option<&Request> {
        let place = self.places.get(&id)?;
        self.recent.get(place - self.forgotten)
    }

    /// Whether `id` is new, in which case it is remembered.
    pub(super) fn take(&mut self, id: RequestId, digest: [u8; 32], handle: Option<Handle>) -> bool {
        if self.places.contains_key(&id) {
            return false;
        }
        if self.recent.len() == WINDOW
            && let Some(oldest) = self.recent.pop_front()
        {
            self.places.remove(&oldest.id);
            self.forgotten += 1;
        }
        self.places.insert(id, self.forgotten + self.recent.len());
        self.recent.push_back(Request { id, digest, handle });
        true
    }
}

pub(super) fn digest_of(agent: AgentId, event: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"input")
        .chain_update(agent.0.to_le_bytes())
        .chain_update(event)
        .finalize()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_forget_the_oldest_beyond_the_window() {
        let mut requests = Requests::default();
        for id in 0..=u128::try_from(WINDOW).unwrap() {
            assert!(requests.take(RequestId(id), [7; 32], None));
        }
        assert!(!requests.take(RequestId(1), [7; 32], None));
        assert!(requests.get(RequestId(0)).is_none());
        let last = RequestId(u128::try_from(WINDOW).unwrap());
        assert_eq!(requests.get(last).map(|request| request.id), Some(last));
        assert!(requests.take(RequestId(0), [7; 32], None));
    }
}
