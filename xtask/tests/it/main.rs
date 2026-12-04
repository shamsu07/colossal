//! Black-box tests of the built `xtask` binary. None runs `ci`, which would recurse into this suite.

#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::float_arithmetic,
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::tests_outside_test_module,
    reason = "test/bench target"
)]

use std::process::Command;

#[test]
fn binary_without_command_exits_with_usage_error() {
    // An empty PATH means a wrong turn into `ci` fails at once (exit 1) instead of recursing into
    // this test suite through the real `cargo` steps.
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .env("PATH", "")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage: cargo xtask ci"));
}
