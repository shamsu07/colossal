//! Servers as programs of their own, on real disks and sockets, which die at any moment.
//!
//! This program runs the tests whose names contain its argument, or all. It also plays the machines
//! that they start, and the workers, gateways and doors of those.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::net::SocketAddr;
use std::num::NonZero;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::{env, panic, thread};

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

/// Tests that need nothing, by the names of their functions.
macro_rules! tests {
    ($($test:ident),* $(,)?) => {
        &[$((stringify!($test), $crate::Needs::Nothing, $test as fn())),*]
    };
}

mod agents;
mod agreement;
mod calls;
#[path = "../../crates/door/tests/door/client.rs"]
mod client;
mod disks;
mod faults;
mod health;
mod http;
#[path = "../../src/server/testing.rs"]
mod keys;
mod leaving;
mod load;
mod machine;
mod machines;
mod people;
mod ports;
mod provider;
mod releases;
mod secrets;
mod starting;
mod wire;

/// Its name, what it needs, and what panics if it fails.
type Test = (&'static str, Needs, fn());

#[derive(Clone, Copy, PartialEq, Eq)]
enum Needs {
    Nothing,
    /// A thousand open calls to a provider, which has a thread for each. A small Mac may not
    /// let a program have the threads of two such tests, so they run one after the other.
    Threads,
    /// The engine in `engine/target`, which takes more tools to build. Such a test runs only if it
    /// is asked for by name.
    Engine,
    /// A computer that does nothing else, since it measures. It runs only by name too.
    Quiet,
}

/// The most tests that run at once, however many processors there are.
const AT_ONCE: usize = 12;

/// The open files that this program may have, and each machine that it starts. Ubuntu allows 1,024 at first.
const FILES: u64 = 10_240;

fn main() -> ExitCode {
    if is_door() {
        let _ = colossal_door::serve();
        return ExitCode::SUCCESS;
    }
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

fn open_more_files() {
    let files = getrlimit(Resource::Nofile);
    let most = files.maximum.map_or(FILES, |most| most.min(FILES));
    if files.current.is_some_and(|now| now < most) {
        let current = Some(most);
        setrlimit(Resource::Nofile, Rlimit { current, ..files }).unwrap();
    }
}

/// A door gets no arguments, but a socket in the place of its output.
fn is_door() -> bool {
    let address = rustix::net::getsockname(rustix::stdio::stdout());
    address.is_ok_and(|address| SocketAddr::try_from(address).is_ok())
}

/// How many tests run at once: two for each processor, since they wait most of the time. More would
/// take each other's processors, and some are about time. GitHub's Mac has only three.
fn at_once() -> usize {
    let processors = thread::available_parallelism().map_or(1, NonZero::get);
    AT_ONCE.min(2 * processors)
}

/// Runs some tests beside each other.
fn run(name: Option<&str>) -> ExitCode {
    open_more_files();
    let tests = agreement::TESTS.iter().chain(agents::TESTS);
    let tests = tests.chain(calls::TESTS).chain(secrets::TESTS);
    let tests = tests
        .chain(releases::TESTS)
        .chain(health::TESTS)
        .chain(starting::TESTS)
        .chain(disks::TESTS)
        .chain(leaving::TESTS)
        .chain(load::TESTS);
    let tests = tests.chain(http::TESTS.into_iter().flatten());
    let tests = tests.filter(|test| name.is_none_or(|name| test.0.contains(name)));
    let (now, later): (Vec<&Test>, Vec<_>) = tests.partition(|(_, needs, _)| {
        matches!(needs, Needs::Nothing | Needs::Threads) || name.is_some()
    });
    for (test, ..) in &later {
        println!("test {test} ... ignored, runs only by name");
    }
    let failed = AtomicUsize::new(0);
    let check = |(test, _, run): &Test| {
        let is_good = panic::catch_unwind(run).is_ok();
        println!("test {test} ... {}", if is_good { "ok" } else { "FAILED" });
        failed.fetch_add(usize::from(!is_good), Relaxed);
    };
    let (large, small): (Vec<&Test>, Vec<_>) = now
        .iter()
        .copied()
        .partition(|(_, needs, _)| *needs == Needs::Threads);
    let next = AtomicUsize::new(0);
    let work = || {
        while let Some(test) = small.get(next.fetch_add(1, Relaxed)) {
            check(test);
        }
    };
    thread::scope(|scope| {
        for _ in 1..at_once() {
            scope.spawn(work);
        }
        large.into_iter().for_each(check);
        work();
    });
    if !now.is_empty() && failed.into_inner() == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
