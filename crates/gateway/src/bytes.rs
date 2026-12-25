//! How this crate writes things down, for the log and between processes.

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Not what was expected, or not all of it. It says no more, since the bytes may hold a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unreadable bytes")]
pub struct Unreadable;

pub(crate) fn encode(it: &impl Serialize) -> Vec<u8> {
    postcard::to_allocvec(it).expect("our own types can be written, and memory doesn't run out")
}

/// Whoever wrote the bytes may lie.
pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Unreadable> {
    match postcard::take_from_bytes(bytes) {
        Ok((it, [])) => Ok(it),
        Ok(_) | Err(_) => Err(Unreadable),
    }
}
