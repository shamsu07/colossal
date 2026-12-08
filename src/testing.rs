//! Test helpers.

use std::path::Path;

use crate::Runtime;

/// Built by `build.rs`.
pub(crate) const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));

/// A one-node group, already leading.
pub(crate) fn lone_node(path: &Path) -> Runtime {
    let mut runtime = Runtime::open(path, 1, &[1]).unwrap();
    runtime.campaign().unwrap();
    runtime
}
