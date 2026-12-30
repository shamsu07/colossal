//! The program of a gateway. It makes the calls that its node sends, each on a thread of its own.
//!
//! The keys come with the calls, and never leave the process but in the header that a tool names.
//! It prints nothing, and leaves no core dump. Its stdout is a file that it only keeps open.

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, PoisonError};
use std::{env, thread};

use colossal_core::{Attempt, Evidence};
use colossal_lock::{Sandbox, lock_down};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::stdio;
use ureq::tls::TlsConfig;
use ureq::unversioned::resolver::DefaultResolver;

use crate::call::{Call, Caller, never_left};
use crate::line::Stop;
use crate::wire::{self, Order, Report};

/// A connection for each call and some more. Many systems start a process with fewer.
const OPEN_FILES: u64 = 4_096;

/// How its one argument begins. What follows is [`Setup::answers`](crate::Setup::answers).
pub(crate) const ANSWERS: &str = "--answers=";

struct Gateway {
    caller: Caller,
    calls: Mutex<HashMap<Attempt, Arc<Stop>>>,
    node: Mutex<UnixStream>,
}

/// Works for the node at its stdin until that closes it. What is still under way then ends with
/// the process.
pub fn serve() -> io::Result<()> {
    let answers = env::args().nth(1);
    let answers = answers.and_then(|it| it.strip_prefix(ANSWERS)?.parse().ok());
    let answers = answers.ok_or_else(|| io::Error::other("a gateway is told its memory"))?;
    set_limits()?;
    lock_down(Sandbox::Gateway)?;
    let mut orders = UnixStream::from(stdio::stdin().try_clone_to_owned()?);
    let gateway = Arc::new(Gateway {
        caller: Caller::new(
            Arc::new(DefaultResolver::default()),
            TlsConfig::default(),
            answers,
        ),
        calls: Mutex::default(),
        node: Mutex::new(orders.try_clone()?),
    });
    gateway.report(&Report::Ready);
    while let Some(order) = wire::read(&mut orders)? {
        match order {
            Order::Call(call) => begin(&gateway, *call),
            Order::Stop(attempt) => gateway.stop(attempt),
        }
    }
    Ok(())
}

fn set_limits() -> io::Result<()> {
    let files = getrlimit(Resource::Nofile);
    let most = files
        .maximum
        .map_or(OPEN_FILES, |most| most.min(OPEN_FILES));
    if files.current.is_some_and(|current| current < most) {
        let files = Rlimit {
            current: Some(most),
            ..files
        };
        setrlimit(Resource::Nofile, files)?;
    }
    let none = Rlimit {
        current: Some(0),
        maximum: Some(0),
    };
    setrlimit(Resource::Core, none)?;
    // Else others of the same user could read the keys from its memory, and a system that hands
    // core dumps to a program does so whatever the limit is.
    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)?;
    Ok(())
}

fn begin(gateway: &Arc<Gateway>, call: Call) {
    let attempt = call.attempt;
    let stop = Arc::new(Stop::default());
    gateway.calls().insert(attempt, stop.clone());
    let on_thread = gateway.clone();
    let made = thread::Builder::new().spawn(move || on_thread.make(&call, &stop));
    if made.is_err() {
        gateway.end(attempt, never_left());
    }
}

impl Gateway {
    fn make(&self, call: &Call, stop: &Stop) {
        let tell = |piece| self.report(&Report::Piece(piece));
        let made = catch_unwind(AssertUnwindSafe(|| self.caller.make(call, stop, tell)));
        // Nobody knows how far a call came whose thread failed.
        let (evidence, _room) = made.unwrap_or((Evidence::Lost, None));
        self.end(call.attempt, evidence);
    }

    fn end(&self, attempt: Attempt, evidence: Evidence) {
        self.calls().remove(&attempt);
        self.report(&Report::Ended(attempt, evidence));
    }

    fn stop(&self, attempt: Attempt) {
        // It may just have ended.
        let stop = self.calls().get(&attempt).cloned();
        if let Some(stop) = stop {
            self.caller.stop(&stop);
        }
    }

    fn calls(&self) -> std::sync::MutexGuard<'_, HashMap<Attempt, Arc<Stop>>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits while the node is behind, and with it the call.
    fn report(&self, report: &Report) {
        let mut node = self.node.lock().unwrap_or_else(PoisonError::into_inner);
        // Another copy of the answer, so only one at a time.
        let frame = wire::encode(report);
        // If the node is gone, `serve` finds out.
        let _ = node.write_all(&frame);
    }
}
