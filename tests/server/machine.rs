//! One machine: a server in a process of its own, which is this test program again. It does what
//! the test tells it, and ends with it.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::{fs, io, process, thread};

use colossal::server::{
    Cluster, Door, Engine, Gateways, Handle, Identity, Probe, Server, Setup, Space, Workers,
};
use colossal_core::{
    Agent, AgentRef, BoundaryId, CodeVersion, Key, Money, Name, Part, RecordNumber, Rows,
    StepNumber, find_agent, find_boundary, items, program_text,
};
use colossal_gateway::Network;
use colossal_node::{Answer, NodeId};
use colossal_store::Memory;
use sha2::{Digest as _, Sha256};

use super::keys;
use super::wire::{self, Order, Outcome, Report, Wish};

/// Tells this program to be a machine. The folder of the test and the machine's number follow.
pub(crate) const ROLE: &str = "machine";
/// How much may change before a machine needs a checkpoint to go on.
pub(crate) const CHANGES: usize = 32 << 20;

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

/// The file with a line for the address of each machine's door.
pub(crate) fn doors(root: &Path) -> PathBuf {
    root.join("doors")
}

/// The directory with what doors show to prove whose they are, if they do.
pub(crate) fn identity(root: &Path) -> PathBuf {
    root.join("identity")
}

/// This program, for playing doors.
pub(crate) fn door(root: &Path) -> PathBuf {
    root.join("door")
}

/// The file with the cluster's key.
pub(crate) fn seal(root: &Path) -> PathBuf {
    root.join("seal")
}

pub(crate) fn module(root: &Path) -> PathBuf {
    root.join("engine.wasm")
}

pub(crate) fn adapter(root: &Path) -> PathBuf {
    root.join("adapter.js")
}

/// The program that shows whether a machine is well.
pub(crate) fn probe(root: &Path) -> PathBuf {
    root.join("probe")
}

/// What it comes to then.
pub(crate) fn outcome(root: &Path) -> PathBuf {
    root.join("outcome")
}

/// This program, for playing gateways.
pub(crate) fn gateway(root: &Path) -> PathBuf {
    root.join("gateway")
}

/// What this machine may use of the disk, if that matters: how many bytes, and how many hundredths
/// of them stay free.
pub(crate) fn space(root: &Path, machine: u16) -> PathBuf {
    root.join(format!("{machine}.space"))
}

/// This program, for playing the workers of this machine.
pub(crate) fn worker(root: &Path, machine: u16) -> PathBuf {
    root.join(format!("{machine}.worker"))
}

/// Runs until it is killed, or until the test is over.
pub(crate) fn run(mut arguments: impl Iterator<Item = String>) {
    let root = PathBuf::from(arguments.next().unwrap());
    let machine = arguments.next().unwrap().parse().unwrap();
    let server = Server::open(setup(&root, machine)).unwrap();
    let handle = server.handle();
    let orders = UnixStream::connect(socket(&root, machine)).unwrap();
    thread::spawn(move || {
        let _ = obey(&handle, orders);
        process::exit(0);
    });
    server.run().unwrap();
}

/// The addresses in a file, one for each machine.
fn read_addresses(file: &Path) -> BTreeMap<NodeId, SocketAddr> {
    let lines = fs::read_to_string(file).unwrap();
    let addresses = lines.lines().map(|line| line.parse().unwrap());
    (1..).map(NodeId).zip(addresses).collect()
}

fn read_space(root: &Path, machine: u16) -> Space {
    let Ok(text) = fs::read_to_string(space(root, machine)) else {
        // However full the disk is that the tests run on.
        let (most, spare) = (None, 0);
        return Space { most, spare };
    };
    let (most, spare) = text.split_once(' ').unwrap();
    Space {
        most: Some(most.parse().unwrap()),
        spare: spare.parse().unwrap(),
    }
}

fn read_identity(root: &Path, machine: u16) -> Option<Identity> {
    let read = |name: &str| fs::read_to_string(keys::keys_of(&identity(root), machine).join(name));
    Some(Identity {
        certificates: read(&format!("node-{machine}.pem")).ok()?,
        key: read("key.pem").ok()?,
    })
}

pub(crate) fn setup(root: &Path, machine: u16) -> Setup {
    let machines = read_addresses(&addresses(root));
    let cluster = if machines.len() == 1 {
        Cluster::Alone
    } else {
        let keys = keys::keys_of(root, machine);
        Cluster::Together {
            listen: machines[&NodeId(machine)],
            machines,
            keys,
        }
    };
    Setup {
        directory: data(root, machine),
        id: NodeId(machine),
        cluster,
        seal: seal(root),
        memory: Memory {
            changes: CHANGES,
            cache: 16 << 20,
        },
        // So little that a machine soon lacks what the others have trimmed.
        log: 1 << 20,
        space: read_space(root, machine),
        workers: Workers {
            program: worker(root, machine),
            engine: Engine {
                module: module(root),
                adapter: adapter(root),
                probe: Probe {
                    text: fs::read_to_string(probe(root)).unwrap(),
                    outcome: fs::read_to_string(outcome(root)).unwrap(),
                },
            },
            processors: 2,
            processes: 20,
            starts: 1 << 30,
        },
        gateways: Gateways {
            program: gateway(root),
            // The tests are the providers.
            network: Network::Private,
            answers: 64 << 20,
        },
        door: Some(Door {
            program: door(root),
            address: read_addresses(&doors(root))[&NodeId(machine)],
            identity: read_identity(root, machine),
        }),
        watch: None,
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
                Answer::Full => Outcome::Full,
                Answer::Current | Answer::Busy | Answer::AskAgain => Outcome::AskAgain,
            });
        }),
        Wish::FindBoundaries(names) => read(handle, reporter, move |rows| {
            let find = |name| find_boundary(rows, BoundaryId::OUTERMOST, name).unwrap();
            let record = |BoundaryId(id)| id >> 10;
            Outcome::Boundaries(names.iter().map(|name| find(name).map(record)).collect())
        }),
        Wish::Prepare(text) => handle.prepare(BoundaryId::OUTERMOST, text, |made| {
            reporter.say(match made {
                Ok(build) => Outcome::Prepared(build),
                Err(fault) => Outcome::Refused(fault.to_string()),
            });
        }),
        Wish::ReadLists { agents, list } => read(handle, reporter, move |rows| {
            let read = |agent| read_list(rows, agent, &list).unwrap();
            Outcome::Lists(agents.iter().map(read).collect())
        }),
        Wish::Leave => handle.leave(),
        Wish::Seal { name, key } => {
            let sealed = handle.seal(BoundaryId::OUTERMOST, &name, key).unwrap();
            reporter.say(Outcome::Sealed(sealed));
        }
        Wish::Describe(agent) => read(handle, reporter, move |rows| {
            Outcome::Description(describe(rows, &agent).unwrap())
        }),
        Wish::ReadMoney(agents) => read(handle, reporter, move |rows| {
            let read = |agent| read_money(rows, agent).unwrap();
            Outcome::Money(agents.iter().map(read).collect())
        }),
        Wish::HashProgram(record) => read(handle, reporter, move |rows| {
            let text = program_text(rows, BoundaryId::OUTERMOST, CodeVersion(record)).unwrap();
            Outcome::Hash(text.map(|text| Sha256::digest(text).into()))
        }),
    }
}

fn describe(rows: &dyn Rows, agent: &Name) -> io::Result<String> {
    let agent = find_agent(rows, BoundaryId::OUTERMOST, agent)?.unwrap();
    let next = AgentRef {
        birth: RecordNumber(agent.birth.0 + 1),
        ..agent
    };
    let keys = [agent, next].map(|agent| Key::Agent(agent, Part::Head));
    let rows = rows.scan(&keys[0]..&keys[1]);
    rows.map(|row| row.map(|(key, row)| format!("{key:?}: {row:?}\n")))
        .collect()
}

fn read_money(rows: &dyn Rows, agent: &Name) -> io::Result<(Money, Money)> {
    let agent = find_agent(rows, BoundaryId::OUTERMOST, agent)?.unwrap();
    let head = rows.get(&Key::Agent(agent, Part::Head))?.unwrap();
    let head = Agent::try_from(head)?;
    let [_, _, all] = head.budget.spending;
    Ok((all.spent, all.held))
}

fn read_list(rows: &dyn Rows, agent: &Name, list: &Name) -> io::Result<Vec<String>> {
    let Some(agent) = find_agent(rows, BoundaryId::OUTERMOST, agent)? else {
        return Ok(Vec::new());
    };
    // As a new turn would see it.
    let items = items(rows, agent, list, 0..u64::MAX, StepNumber(1))?;
    let texts = items.into_iter().map(String::from_utf8);
    texts.map(|text| text.map_err(io::Error::other)).collect()
}

fn read(
    handle: &Handle,
    reporter: Reporter,
    look: impl FnOnce(&dyn Rows) -> Outcome + Send + 'static,
) {
    handle.read(move |rows| reporter.say(rows.map_or(Outcome::AskAgain, look)));
}
