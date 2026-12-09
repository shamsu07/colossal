//! Test helpers.

/// Built by `build.rs`.
pub(crate) const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));
