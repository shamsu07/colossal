//! `colossal serve DIR` runs the machine of a directory. Before it starts it says what it takes of
//! this computer, and if it can't start, what is in the way.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, ErrorKind};
use std::net::{SocketAddr, TcpListener, ToSocketAddrs as _};
use std::path::Path;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, process, thread};

use colossal::server::{
    Cluster, Door, Engine, Error, Gateways, Handle, Probe, Server, Setup, Space, Watch, Workers,
};
use colossal_core::{Caller, Command, HashKey, Limits, Refusal, Request, RequestId, Time};
use colossal_door::Hash;
use colossal_node::{Answer, NodeId, Submission};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::arguments::Arguments;
use crate::failure::{Failure, Kind, Result};
use crate::screen::{Screen, bytes, note};
use crate::settings::{self, Bytes, Machine, Network, Settings};

pub(crate) mod computer;
mod logs;
pub(crate) mod parts;

use computer::{Computer, Disk};
use logs::Printer;
use parts::Parts;

/// A checkpoint is taken when the log has grown by so much. A machine that starts reads as much again,
/// and one that lacks more needs a copy of everything.
const LOG: usize = 256 << 20;
/// The files that a busy machine has open: a few for each worker, gateway and other machine.
const FILES: u64 = 16_384;
/// How long to wait for the other machines before saying so.
const QUIET: Duration = Duration::from_secs(5);
/// How long the children of a machine that was killed may take to end.
const LAST_ONES: Duration = Duration::from_secs(3);
const AGAIN: Duration = Duration::from_millis(200);
/// What the first person is called.
pub(crate) const FIRST: &str = "first";

pub(crate) fn run(arguments: &Arguments, _: Screen) -> Result<()> {
    let machine = Machine::open(Path::new(arguments.value("DIR")))?;
    let (watch, printer) = Printer::start();
    let (setup, first) = prepare(&machine, watch)?;
    note(describe(&machine, &setup)?);
    let server = Server::open(setup).map_err(|error| explain(&error))?;
    leave_when_asked(server.handle())?;
    let handle = server.handle();
    let is_alone = machine.settings.machines.is_empty();
    let ready = format!(
        "Ready. People come in at {}.",
        machine.settings.door.address
    );
    thread::spawn(move || {
        begin(&handle, first, is_alone);
        note(ready);
    });
    server.run().map_err(|error| explain(&error))?;
    printer.end();
    note("It has left.");
    Ok(())
}

/// Everything that has to be right before a machine starts. Returns the hash of the first person's key,
/// too.
pub(crate) fn prepare(machine: &Machine, watch: Watch) -> Result<(Setup, Hash)> {
    machine.check_secrets()?;
    // The server holds it from its start on. This is so that nobody blames its ports before.
    drop(lock(machine)?);
    let first = first_person(machine)?;
    wait_for_ports(machine)?;
    raise_limits();
    Ok((setup(machine, watch)?, first))
}

/// Whether the engine is still to be compiled.
pub(crate) fn is_first_start(setup: &Setup) -> bool {
    !setup.directory.join("engine").exists()
}

/// Has the machine leave at the first Ctrl-C, or whenever the system asks, and ends it at the second.
pub(crate) fn leave_when_asked(handle: Handle) -> Result<()> {
    let mut signals = Signals::new([SIGTERM, SIGINT]).map_err(|error| {
        let what = format!("this computer won't say when the machine has to end: {error}");
        Failure::here(what, "Start it again.")
    })?;
    thread::spawn(move || {
        let mut signals = signals.forever();
        if signals.next().is_some() {
            note(
                "Leaving. It begins nothing new, and waits for its calls for up to 20 seconds. Asked \
                 again, it ends at once.",
            );
            handle.leave();
        }
        if signals.next().is_some() {
            process::exit(Kind::Here.exit_code().into());
        }
    });
    Ok(())
}

/// Two servers with one directory would destroy each other's data.
pub(crate) fn lock(machine: &Machine) -> Result<File> {
    let data = machine.path(settings::DATA);
    let folder = File::open(&data).map_err(|error| settings::unreadable(&data, &error))?;
    match folder.try_lock() {
        Ok(()) => Ok(folder),
        Err(_) => Err(Failure::here(
            format!("this machine runs already, with {}", data.display()),
            "`colossal status` shows how it is.",
        )),
    }
}

pub(crate) fn first_person(machine: &Machine) -> Result<Hash> {
    let file = machine.path(settings::FIRST_PERSON);
    let hash = fs::read_to_string(&file).map_err(|error| settings::unreadable(&file, &error))?;
    hash.trim().to_owned().try_into().map_err(|error| {
        let what = format!("{} can't be used: {error}", file.display());
        Failure::here(what, "Copy it from the directory of another machine.")
    })
}

/// Most systems give a program 256 or 1,024 files, unless it asks for more.
fn raise_limits() {
    let files = getrlimit(Resource::Nofile);
    let most = files.maximum.map_or(FILES, |most| most.min(FILES));
    if files.current.is_some_and(|current| current < most) {
        let current = Some(most);
        // Without them there is less room, and `colossal doctor` says so.
        let _ = setrlimit(Resource::Nofile, Rlimit { current, ..files });
    }
}

fn setup(machine: &Machine, watch: Watch) -> Result<Setup> {
    let settings = &machine.settings;
    let computer = Computer::of(&settings.computer).map_err(|error| unknown(&error))?;
    let parts = Parts::find()?;
    Ok(Setup {
        directory: machine.path(settings::DATA),
        id: NodeId(settings.machine),
        cluster: cluster(machine)?,
        seal: machine.path(settings::CLUSTER_KEY),
        memory: computer.state(),
        log: LOG,
        space: Space {
            most: settings.computer.disk.map(|Bytes(most)| most),
            spare: settings.computer.spare,
        },
        workers: workers(machine)?,
        gateways: Gateways {
            program: parts.gateway,
            network: match settings.tools.network {
                Network::Public => colossal_gateway::Network::Public,
                Network::Private => colossal_gateway::Network::Private,
            },
            answers: computer.answers(),
        },
        door: Some(Door {
            program: parts.door,
            address: settings.door.address,
            identity: machine.identity()?,
        }),
        watch: Some(watch),
    })
}

/// What it takes to run agents' programs as this machine does.
pub(crate) fn workers(machine: &Machine) -> Result<Workers> {
    let share = &machine.settings.computer;
    let computer = Computer::of(share).map_err(|error| unknown(&error))?;
    let disk = Disk::of(&machine.path(settings::DATA), share).map_err(|error| unknown(&error))?;
    let parts = Parts::find()?;
    Ok(Workers {
        program: parts.worker,
        engine: Engine {
            module: parts.engine,
            adapter: parts.adapter,
            probe: Probe::new(),
        },
        processors: computer.workers(),
        processes: computer.processes(),
        starts: disk.starts(),
    })
}

fn unknown(error: &io::Error) -> Failure {
    Failure::here(
        format!("this computer doesn't say what it has: {error}"),
        "Give `memory` and `processors` in colossal.toml.",
    )
}

fn cluster(machine: &Machine) -> Result<Cluster> {
    let Some(listen) = machine.settings.listen else {
        return Ok(Cluster::Alone);
    };
    let mut machines = BTreeMap::new();
    for (number, address) in (1..).zip(&machine.settings.machines) {
        let found = if number == machine.settings.machine {
            // It may not know its own name, which it only shows to people.
            find(number, address).unwrap_or(listen)
        } else {
            find(number, address)?
        };
        machines.insert(NodeId(number), found);
    }
    Ok(Cluster::Together {
        listen,
        machines,
        keys: machine.path(settings::PEERS),
    })
}

/// The address behind a name.
pub(crate) fn find(number: u16, address: &str) -> Result<SocketAddr> {
    let found = address.to_socket_addrs().and_then(|mut all| {
        let first = all.next();
        first.ok_or_else(|| io::Error::other("the name has no address"))
    });
    found.map_err(|error| {
        let what = format!("machine {number} can't be found at {address}: {error}");
        Failure::here(
            what,
            "Correct `machines` in colossal.toml, or this computer's DNS.",
        )
    })
}

/// What the machine takes and where it is.
fn describe(machine: &Machine, setup: &Setup) -> Result<String> {
    let settings = &machine.settings;
    let computer = Computer::of(&settings.computer);
    let disk = Disk::of(&setup.directory, &settings.computer);
    let (Ok(computer), Ok(disk)) = (computer, disk) else {
        return Err(Failure::here("this computer has changed", "Start again."));
    };
    let bytes_of = |count: usize| bytes(u64::try_from(count).unwrap_or(u64::MAX));
    let mut lines = vec![
        format!(
            "Machine {} of {}",
            settings.machine,
            settings.machines.len().max(1)
        ),
        format!(
            "  memory      {}, of which {} for changes, {} for the cache and {} for long answers",
            bytes(computer.memory),
            bytes_of(setup.memory.changes),
            bytes_of(setup.memory.cache),
            bytes(setup.gateways.answers),
        ),
        format!(
            "  processors  {}, of which {} run agents, in at most {} processes",
            computer.processors, setup.workers.processors, setup.workers.processes,
        ),
        format!(
            "  disk        {} free of {}, and nothing new begins below {}",
            bytes(disk.free),
            bytes(disk.total),
            bytes(disk.spare),
        ),
    ];
    if let Some(listen) = settings.listen {
        lines.push(format!("  listens     for the other machines at {listen}"));
    }
    if disk.free < disk.spare {
        lines.push("The disk is nearly full. Make room, or this machine takes nothing new.".into());
    }
    if is_first_start(setup) {
        lines.push("This is its first start, which takes some seconds longer.".into());
    }
    Ok(lines.join("\n"))
}

/// Makes the cluster at its very first start, and waits until it answers. Every machine tries, and
/// the first one makes it.
pub(crate) fn begin(handle: &Handle, Hash(key): Hash, is_alone: bool) {
    let start = Instant::now();
    let mut is_quiet = !is_alone;
    let mut random = [0; 40];
    getrandom::fill(&mut random).expect("the server has just drawn some, too");
    let (nonce, hash_key) = random.split_first_chunk().expect("there are 40");
    let hash_key = HashKey(hash_key.try_into().expect("32 are left"));
    let made = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let request = Request {
        caller: Caller::FIRST,
        id: RequestId {
            made: Time(u64::try_from(made.as_millis()).unwrap_or(u64::MAX)),
            nonce: u64::from_be_bytes(*nonce),
        },
        digest: key,
    };
    let command = Command::Begin {
        hash_key,
        limits: Limits::NONE,
        name: FIRST.into(),
        key,
    };
    loop {
        let submission = Submission {
            request,
            command: command.clone(),
        };
        let (answers, answer) = channel();
        handle.submit(submission, move |answer| {
            // Whoever waits for it is there until it comes.
            let _ = answers.send(answer);
        });
        match answer.recv() {
            // If there is no answer, the server has ended, and says why.
            Ok(Answer::Done(_) | Answer::Refused(Refusal::HasBegun)) | Err(_) => return,
            Ok(Answer::Refused(refusal)) => {
                note(format!("The cluster can't begin: {refusal}"));
                return;
            }
            Ok(Answer::Current | Answer::Busy | Answer::Full | Answer::AskAgain) => {}
        }
        if is_quiet && start.elapsed() > QUIET {
            is_quiet = false;
            note(
                "Waiting for the other machines. Start them too. If they run, \
                 `colossal doctor` finds out whether they reach each other.",
            );
        }
        thread::sleep(AGAIN);
    }
}

/// Why a server ended, for someone who doesn't know what is inside.
pub(crate) fn explain(error: &Error) -> Failure {
    if matches!(error, Error::Io(error) if error.kind() == ErrorKind::StorageFull) {
        return Failure::here(
            "the disk is full",
            "Make room and start again. Nothing is lost.",
        );
    }
    if matches!(error, Error::InUse { .. }) {
        return Failure::here(error.to_string(), "`colossal status` shows how it is.");
    }
    if matches!(error, Error::Key { .. }) {
        let next = "`colossal init` made it. Copy the machine's directory again.";
        return Failure::here(error.to_string(), next);
    }
    let next = "Nothing that was saved is lost. Start again, and if it ends again, ask us.";
    Failure::here(format!("the server ended: {error}"), next)
}

/// The first address of this machine at which it can't listen, if there is one.
pub(crate) fn blocked(settings: &Settings) -> Option<Failure> {
    let listen = settings.listen.map(|listen| ("listen", listen));
    let door = ("address", settings.door.address);
    let mut all = listen.into_iter().chain([door]);
    all.find_map(|(name, address)| {
        let error = TcpListener::bind(address).err()?;
        Some(blocked_by(name, address, &error))
    })
}

/// Children of an earlier start may still have them for a moment.
fn wait_for_ports(machine: &Machine) -> Result<()> {
    let start = Instant::now();
    loop {
        match blocked(&machine.settings) {
            None => return Ok(()),
            Some(failure) if start.elapsed() > LAST_ONES => return Err(failure),
            Some(_) => thread::sleep(AGAIN),
        }
    }
}

/// Why nobody can listen at an address, which has this name in the settings.
fn blocked_by(name: &str, address: SocketAddr, error: &io::Error) -> Failure {
    let next = format!("End that program, or change `{name}` in colossal.toml.");
    match error.kind() {
        ErrorKind::AddrInUse => {
            Failure::here(format!("another program listens at {address}"), next)
        }
        ErrorKind::AddrNotAvailable => Failure::here(
            format!("{address} is no address of this computer"),
            format!("Change `{name}` in colossal.toml. 0.0.0.0 stands for all that it has."),
        ),
        ErrorKind::PermissionDenied => Failure::here(
            format!("this user may not listen at {address}"),
            format!("Take a port above 1023 for `{name}` in colossal.toml."),
        ),
        _ => Failure::here(format!("nobody can listen at {address}: {error}"), next),
    }
}
