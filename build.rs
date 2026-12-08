//! Compiles the example `counter` agent to Wasm, so the demo and the tests can embed it.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    let target_dir = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets it")).join("agents");

    let status = Command::new(env::var_os("CARGO").expect("cargo sets it"))
        .args(["build", "--release", "--target", "wasm32-unknown-unknown"])
        .arg("--manifest-path")
        .arg(root.join("agents/counter/Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        // Flags meant for this crate's host build must not leak into the Wasm build.
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .status()
        .expect("cargo runs");
    assert!(status.success(), "building the counter agent failed");

    let wasm = target_dir.join("wasm32-unknown-unknown/release/counter.wasm");
    println!("cargo::rustc-env=COUNTER_WASM={}", wasm.display());
    println!("cargo::rerun-if-changed=agents/counter");
}
