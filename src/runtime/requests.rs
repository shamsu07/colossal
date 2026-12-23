//! The keyed inputs and grants a partition took lately, so that a retry takes effect once.
//!
//! Replicas must remember the same ones, so each one taken here is also in the journal.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::agent::{AgentId, Handle};
use crate::record::RequestId;

/// Number of keyed inputs and grants in each partition's shared retry window.
const WINDOW: usize = 100_000;

/// How many requests go in a chunk. The first one taken after a snapshot copies a chunk.
const CHUNK: usize = 1_000;

/// The partition's last `WINDOW` requests. Every replica forgets them in the same order.
#[derive(Default)]
pub(super) struct Requests {
    recent: Recent,
    /// Where each request is, counting those already forgotten.
    places: HashMap<RequestId, usize>,
}

/// The requests of a moment, oldest first, in chunks that a snapshot shares and can go through
/// elsewhere.
#[derive(Clone, Default)]
pub(super) struct Recent {
    chunks: VecDeque<Arc<Vec<Request>>>,
    /// The chunks start with the one that the next to be forgotten is in.
    forgotten: usize,
}

#[derive(Clone)]
pub(super) struct Request {
    pub(super) id: RequestId,
    /// Of what the request carried, to catch an id reused for another.
    pub(super) digest: [u8; 32],
    /// What a grant returned.
    pub(super) handle: Option<Handle>,
}

impl Recent {
    pub(super) fn iter(&self) -> impl Iterator<Item = &Request> {
        let requests = self.chunks.iter().flat_map(|chunk| chunk.iter());
        requests.skip(self.forgotten % CHUNK)
    }

    fn get(&self, place: usize) -> &Request {
        let chunk = place / CHUNK - self.forgotten / CHUNK;
        &self.chunks[chunk][place % CHUNK]
    }
}

impl Requests {
    pub(super) fn recent(&self) -> Recent {
        self.recent.clone()
    }

    pub(super) fn get(&self, id: RequestId) -> Option<&Request> {
        let place = self.places.get(&id)?;
        Some(self.recent.get(*place))
    }

    /// Whether `id` is new, in which case it is remembered.
    pub(super) fn take(&mut self, id: RequestId, digest: [u8; 32], handle: Option<Handle>) -> bool {
        if self.places.contains_key(&id) {
            return false;
        }
        let recent = &mut self.recent;
        if self.places.len() == WINDOW {
            self.places.remove(&recent.get(recent.forgotten).id);
            recent.forgotten += 1;
            if recent.forgotten.is_multiple_of(CHUNK) {
                recent.chunks.pop_front();
            }
        }
        let place = recent.forgotten + self.places.len();
        self.places.insert(id, place);
        if place.is_multiple_of(CHUNK) {
            recent.chunks.push_back(Arc::default());
        }
        let last = recent.chunks.back_mut().expect("a chunk has room");
        Arc::make_mut(last).push(Request { id, digest, handle });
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

    #[test]
    fn a_snapshot_keeps_the_window_as_it_was() {
        let ids = |recent: &Recent| {
            recent
                .iter()
                .map(|request| request.id.0)
                .collect::<Vec<_>>()
        };
        let window = u128::try_from(WINDOW).unwrap();
        let mut requests = Requests::default();
        for id in 0..window + 1_500 {
            assert!(requests.take(RequestId(id), [7; 32], None));
        }
        let recent = requests.recent();
        for id in window + 1_500..window + 3_500 {
            assert!(requests.take(RequestId(id), [7; 32], None));
        }
        assert_eq!(ids(&recent), Vec::from_iter(1_500..window + 1_500));
        assert_eq!(ids(&requests.recent), Vec::from_iter(3_500..window + 3_500));
    }
}
