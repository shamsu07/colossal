//! Repository automation for Colossal, run as `cargo xtask <command>` (standards §2).
//!
//! `cargo xtask ci` runs every automated per-PR check locally, in CI order, and stops at the first
//! failure (standards §10). The checks are one declarative table, [`CI_STEPS`].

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
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::exit,
    reason = "xtask target"
)]

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{Command, ExitCode, ExitStatus};

/// The repository root: the parent of `xtask/`, fixed at compile time so that `xtask` runs from
/// any working directory.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");

/// Every per-PR check, in CI order (standards §10). The doc-test step joins when the first library
/// crate lands, because `cargo test --doc` fails without a library target.
const CI_STEPS: &[Step] = &[
    Step {
        name: "fmt",
        program: "cargo",
        args: &["fmt", "--all", "--check"],
        env: &[],
    },
    Step {
        name: "clippy",
        program: "cargo",
        args: &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
        env: &[],
    },
    Step {
        name: "nextest",
        program: "cargo",
        args: &["nextest", "run", "--workspace", "--locked"],
        env: &[],
    },
    Step {
        name: "doc",
        program: "cargo",
        args: &["doc", "--workspace", "--no-deps", "--locked"],
        env: &[("RUSTDOCFLAGS", "-D warnings")],
    },
];

/// One check: a program run from the repository root, inheriting stdout and stderr.
#[derive(Debug)]
struct Step {
    name: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    /// Variables set on top of the inherited environment.
    env: &'static [(&'static str, &'static str)],
}

/// Why a step failed.
#[derive(Debug)]
enum Failure {
    /// The program could not be started.
    Spawn(io::Error),
    /// The program exited unsuccessfully.
    Exit(ExitStatus),
}

fn main() -> ExitCode {
    dispatch(std::env::args_os().nth(1).as_deref())
}

/// Runs the command named by the first argument. Anything else is a usage error, exit code 2.
fn dispatch(command: Option<&OsStr>) -> ExitCode {
    if command == Some(OsStr::new("ci")) {
        ci()
    } else {
        eprintln!("usage: cargo xtask ci");
        ExitCode::from(2)
    }
}

/// Runs [`CI_STEPS`] and reports the result: exit code 0 if every step passes, 1 otherwise.
fn ci() -> ExitCode {
    match run(CI_STEPS, Path::new(ROOT)) {
        Ok(()) => {
            println!("xtask: ci passed");
            ExitCode::SUCCESS
        }
        Err((step, Failure::Spawn(error))) => {
            eprintln!("xtask: step `{}` could not start: {error}", step.name);
            ExitCode::FAILURE
        }
        Err((step, Failure::Exit(status))) => {
            eprintln!("xtask: step `{}` failed: {status}", step.name);
            ExitCode::FAILURE
        }
    }
}

/// Runs `steps` in order from `root`. Stops at the first step that fails, and returns it.
fn run<'s>(steps: &'s [Step], root: &Path) -> Result<(), (&'s Step, Failure)> {
    for step in steps {
        println!("xtask: running {}", step.name);
        let result = Command::new(step.program)
            .args(step.args)
            .envs(step.env.iter().copied())
            .current_dir(root)
            .status();
        match result {
            Ok(status) if status.success() => {}
            Ok(status) => return Err((step, Failure::Exit(status))),
            Err(error) => return Err((step, Failure::Spawn(error))),
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::shadow_unrelated,
    reason = "test code"
)]
mod tests {
    use super::*;

    #[test]
    fn ci_steps_follow_standards_order() {
        let names: Vec<_> = CI_STEPS.iter().map(|step| step.name).collect();
        let commands: Vec<_> = CI_STEPS
            .iter()
            .map(|step| format!("{} {}", step.program, step.args.join(" ")))
            .collect();

        assert_eq!(names, ["fmt", "clippy", "nextest", "doc"]);
        assert_eq!(
            commands,
            [
                "cargo fmt --all --check",
                "cargo clippy --workspace --all-targets --locked -- -D warnings",
                "cargo nextest run --workspace --locked",
                "cargo doc --workspace --no-deps --locked",
            ]
        );
    }

    #[test]
    fn ci_doc_step_denies_warnings() {
        let doc_env = CI_STEPS
            .iter()
            .find(|step| step.name == "doc")
            .map(|step| step.env);
        assert_eq!(doc_env, Some(&[("RUSTDOCFLAGS", "-D warnings")][..]));
    }

    #[test]
    fn run_stops_at_first_failing_step() {
        let root = std::env::temp_dir().join(format!("xtask-run-stops-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let steps = [
            Step {
                name: "first",
                program: "true",
                args: &[],
                env: &[],
            },
            Step {
                name: "second",
                program: "false",
                args: &[],
                env: &[],
            },
            Step {
                name: "third",
                program: "mkdir",
                args: &["third-started"],
                env: &[],
            },
        ];

        let result = run(&steps, &root);
        let third_started = root.join("third-started").exists();
        std::fs::remove_dir_all(&root).unwrap();

        assert!(
            matches!(&result, Err((step, Failure::Exit(_))) if step.name == "second"),
            "{result:?}"
        );
        assert!(!third_started, "the third step ran");
    }

    #[test]
    fn run_reports_spawn_failure() {
        let steps = [Step {
            name: "missing",
            program: "xtask-no-such-program",
            args: &[],
            env: &[],
        }];

        let result = run(&steps, Path::new(ROOT));

        assert!(
            matches!(&result, Err((step, Failure::Spawn(_))) if step.name == "missing"),
            "{result:?}"
        );
    }

    #[test]
    fn unknown_command_is_a_usage_error() {
        assert_eq!(dispatch(Some(OsStr::new("bogus"))), ExitCode::from(2));
        assert_eq!(dispatch(None), ExitCode::from(2));
    }
}
