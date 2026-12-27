//! Servers as programs of their own, on real disks and sockets, which die at any moment.
//!
//! This program runs the tests whose names contain its argument, or all. It also plays the machines
//! that they start, and the workers and gateways of those.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::process::ExitCode;
use std::{env, thread};

mod agents;
mod agreement;
mod calls;
mod faults;
#[path = "../../src/server/testing.rs"]
mod keys;
mod load;
mod machine;
mod machines;
mod people;
mod provider;
mod secrets;
mod wire;

/// Its name, what it needs, and what panics if it fails.
type Test = (&'static str, Needs, fn());

#[derive(Clone, Copy, PartialEq, Eq)]
enum Needs {
    Nothing,
    /// The engine in `engine/target`, which takes more tools to build. Such a test runs only if it
    /// is asked for by name.
    Engine,
    /// A computer that does nothing else, since it measures. It runs only by name too.
    Quiet,
}

fn main() -> ExitCode {
    let mut arguments = env::args().skip(1);
    let first = arguments.next();
    match first.as_deref() {
        Some(machine::ROLE) => machine::run(arguments),
        // This is how the pool starts a worker.
        Some(memory) if memory.parse::<u64>().is_ok() => {
            // The pool sees the process end.
            let _ = colossal_worker::serve();
        }
        // And like this, a gateway.
        Some(memory) if memory.starts_with("--answers=") => {
            let _ = colossal_gateway::serve();
        }
        name => return run(name.filter(|name| !name.starts_with('-'))),
    }
    ExitCode::SUCCESS
}

/// Runs tests beside each other, since they wait most of the time.
fn run(name: Option<&str>) -> ExitCode {
    let tests = agreement::TESTS.iter().chain(agents::TESTS);
    let tests = tests.chain(calls::TESTS).chain(secrets::TESTS);
    let tests = tests.chain(load::TESTS);
    let tests = tests.filter(|test| name.is_none_or(|name| test.0.contains(name)));
    let (now, later): (Vec<&Test>, Vec<_>) =
        tests.partition(|(_, needs, _)| *needs == Needs::Nothing || name.is_some());
    for (test, ..) in &later {
        println!("test {test} ... ignored, runs only by name");
    }
    let running = now.iter().map(|(test, _, run)| (test, thread::spawn(run)));
    let running: Vec<_> = running.collect();
    let mut is_well = !running.is_empty();
    for (test, thread) in running {
        let is_good = thread.join().is_ok();
        println!("test {test} ... {}", if is_good { "ok" } else { "FAILED" });
        is_well &= is_good;
    }
    if is_well {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
