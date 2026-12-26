//! One machine: a server in a process of its own, which is this test program again. It does what
//! the test tells it, and ends with it.

use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::{env, fs, io, process, thread};

use colossal::server::{Cluster, Handle, Server, Setup};
use colossal_core::{BoundaryId, CodeVersion, Rows, find_boundary, program_text};
use colossal_node::{Answer, NodeId};
use colossal_store::Memory;
use sha2::{Digest as _, Sha256};

use super::keys;
use super::wire::{self, Order, Outcome, Report, Wish};

/// Where the test keeps everything, and which machine this is.
pub(crate) const ROOT: &str = "COLOSSAL_TEST_ROOT";
pub(crate) const MACHINE: &str = "COLOSSAL_TEST_MACHINE";
/// How much may change before a machine needs a checkpoint to go on.
pub(crate) const CHANGES: usize = 32 << 20;
/// The name of the test below.
pub(crate) const TEST: &str = "machine::runs_until_it_is_killed";

pub(crate) fn socket(root: &Path, machine: u16) -> PathBuf {
    root.join(format!("{machine}.sock"))
}

pub(crate) fn data(root: &Path, machine: u16) -> PathBuf {
    root.join(machine.to_string())
}

/// The file with a line for each machine's address.
pub(crate) fn addresses(root: &Path) -> PathBuf {
    root.join("machines")
}

#[test]
#[ignore = "the other tests start it"]
fn runs_until_it_is_killed() {
    let (Ok(root), Ok(machine)) = (env::var(ROOT), env::var(MACHINE)) else {
        return;
    };
    let (root, machine) = (PathBuf::from(root), machine.parse().unwrap());
    let server = Server::open(setup(&root, machine)).unwrap();
    let handle = server.handle();
    let orders = UnixStream::connect(socket(&root, machine)).unwrap();
    thread::spawn(move || {
        let _ = obey(&handle, orders);
        // The test is over.
        process::exit(0);
    });
    server.run().unwrap();
}

fn setup(root: &Path, machine: u16) -> Setup {
    let lines = fs::read_to_string(addresses(root)).unwrap();
    let machines: BTreeMap<_, _> = (1..)
        .map(NodeId)
        .zip(lines.lines().map(|line| line.parse().unwrap()))
        .collect();
    let cluster = if machines.len() == 1 {
        Cluster::Alone
    } else {
        let keys = keys::keys_of(root, machine);
        Cluster::Together { machines, keys }
    };
    Setup {
        directory: data(root, machine),
        id: NodeId(machine),
        cluster,
        memory: Memory {
            changes: CHANGES,
            cache: 16 << 20,
        },
        // So little that a machine soon lacks what the others have trimmed.
        log: 1 << 20,
    }
}

fn obey(handle: &Handle, mut orders: UnixStream) -> io::Result<()> {
    let (reports, waiting) = channel::<Report>();
    let mut socket = orders.try_clone()?;
    thread::spawn(move || {
        for report in waiting {
            if wire::send(&mut socket, &report).is_err() {
                break;
            }
        }
    });
    loop {
        let Order { number, wish } = wire::receive(&mut orders)?;
        fulfil(handle, wish, Reporter(number, reports.clone()));
    }
}

struct Reporter(u64, Sender<Report>);

impl Reporter {
    fn say(self, outcome: Outcome) {
        let Self(number, reports) = self;
        reports.send(Report { number, outcome }).unwrap();
    }
}

fn fulfil(handle: &Handle, wish: Wish, reporter: Reporter) {
    match wish {
        Wish::Submit(submission) => handle.submit(*submission, move |answer| {
            reporter.say(match answer {
                Answer::Done(record) => Outcome::Accepted(record.0),
                Answer::Refused(refusal) => Outcome::Refused(refusal.to_string()),
                Answer::Current | Answer::Busy | Answer::AskAgain => Outcome::AskAgain,
            });
        }),
        Wish::FindBoundaries(names) => read(handle, reporter, move |rows| {
            let find = |name| find_boundary(rows, BoundaryId::OUTERMOST, name).unwrap();
            let record = |BoundaryId(id)| id >> 10;
            Outcome::Boundaries(names.iter().map(|name| find(name).map(record)).collect())
        }),
        Wish::HashProgram(record) => read(handle, reporter, move |rows| {
            let text = program_text(rows, BoundaryId::OUTERMOST, CodeVersion(record)).unwrap();
            Outcome::Hash(text.map(|text| Sha256::digest(text).into()))
        }),
    }
}

fn read(
    handle: &Handle,
    reporter: Reporter,
    look: impl FnOnce(&dyn Rows) -> Outcome + Send + 'static,
) {
    handle.read(move |rows| reporter.say(rows.map_or(Outcome::AskAgain, look)));
}
