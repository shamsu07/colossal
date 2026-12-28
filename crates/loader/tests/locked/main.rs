//! Tries to break each promise of the lock from inside a process that is locked down as a worker
//! is. Started with an attempt's name, this program makes it, and otherwise it runs all of them.
//! Each is also made without the lock, where it has to succeed: otherwise it would prove nothing.
//!
//! It is here and not beside the lock because some attempts take `unsafe`. For the same reason `calls`
//! has some that a gateway and a door make.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::fs::File;
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{ExitStatusExt, parent_id};
use std::path::PathBuf;
use std::process::{self, Command};
use std::{env, fs};

use colossal_lock::{Sandbox, lock_down};
#[cfg(target_os = "linux")]
use rustix::mm::ProtFlags;
use rustix::process::{Pid, Signal, kill_process};
#[cfg(target_os = "linux")]
use rustix::stdio::{stderr, stdout};
use wasmtime_48::Engine;

#[cfg(target_os = "linux")]
mod calls;
#[cfg(target_os = "linux")]
mod memory;

const MEMORY: usize = 256 << 20;
const REFUSED: i32 = 42;

/// Things to reach for, all of them known before the lock.
#[cfg_attr(
    not(target_os = "linux"),
    expect(
        dead_code,
        reason = "only Linux keeps a process from making machine code"
    )
)]
struct Target {
    folder: PathBuf,
    address: String,
    /// Has compiled something already.
    compiler: Engine,
    wasm: Vec<u8>,
}

/// Says whether it got what it wanted.
type Attempt = fn(&Target) -> bool;

const ATTEMPTS: [(&str, Attempt); 7] = [
    ("read a file", |target| {
        fs::read(target.folder.join("secret")).is_ok()
    }),
    ("write a file", |target| {
        fs::write(target.folder.join("new"), "x").is_ok()
    }),
    ("list a folder", |target| {
        fs::read_dir(&target.folder).is_ok()
    }),
    ("connect over the network", |target| {
        TcpStream::connect(&target.address).is_ok()
    }),
    ("connect to a socket of this machine", |target| {
        UnixStream::connect(target.folder.join("socket")).is_ok()
    }),
    ("start a program", |_| {
        Command::new("/usr/bin/true").status().is_ok()
    }),
    ("signal another process", |_| {
        let parent = i32::try_from(parent_id()).ok().and_then(Pid::from_raw);
        kill_process(parent.unwrap(), Signal::CONT).is_ok()
    }),
];

/// What only the lock on Linux promises.
#[cfg(target_os = "linux")]
const LINUX_ATTEMPTS: [(&str, Attempt); 13] = [
    ("start a thread", |_| {
        std::thread::Builder::new().spawn(|| ()).is_ok()
    }),
    ("make machine code", |target| {
        wasmtime_48::Module::new(&target.compiler, &target.wasm).is_ok()
    }),
    ("use more memory", |_| {
        Vec::<u8>::new().try_reserve_exact(2 * MEMORY).is_ok()
    }),
    ("use shared memory", |_| memory::shared()),
    ("use memory as a stack", |_| memory::as_a_stack()),
    ("stretch its own stack", |_| memory::a_longer_stack()),
    ("fill memory and give up writing to it", |_| {
        memory::no_longer_writable()
    }),
    ("make the kernel keep many tables", |_| memory::far_apart()),
    ("make a file in memory", |_| {
        rustix::fs::memfd_create("x", rustix::fs::MemfdFlags::empty()).is_ok()
    }),
    ("read the file that all workers share", |_| {
        rustix::io::read(stdout(), &mut [0; 1]).is_ok()
    }),
    ("map the file that all workers share", |_| {
        memory::from_file(stdout(), ProtFlags::READ | ProtFlags::WRITE)
    }),
    ("make its start machine code", |_| {
        memory::from_file(stderr(), ProtFlags::READ | ProtFlags::EXEC)
    }),
    ("change its limits", |_| {
        use rustix::process::{Resource, getrlimit, setrlimit};
        setrlimit(Resource::Data, getrlimit(Resource::Data)).is_ok()
    }),
];
#[cfg(not(target_os = "linux"))]
const LINUX_ATTEMPTS: [(&str, Attempt); 0] = [];

fn attempts() -> impl Iterator<Item = (&'static str, Attempt)> {
    ATTEMPTS.into_iter().chain(LINUX_ATTEMPTS)
}

fn main() {
    let arguments: Vec<_> = env::args().skip(1).collect();
    if let [name, lock, folder, address] = &arguments[..] {
        let (_, attempt) = attempts().find(|(attempt, _)| attempt == name).unwrap();
        process::exit(make(attempt, lock == "locked", folder, address));
    }
    #[cfg(target_os = "linux")]
    match &arguments[..] {
        [name, lock] if name == calls::NAME => return calls::check(lock),
        _ => calls::run_all(),
    }

    let folder = tempfile::tempdir().unwrap();
    fs::write(folder.path().join("secret"), "x").unwrap();
    let _socket = UnixListener::bind(folder.path().join("socket")).unwrap();
    let network = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = network.local_addr().unwrap().to_string();
    let secret = || File::open(folder.path().join("secret")).unwrap();
    let run = |name, lock| {
        Command::new(env::current_exe().unwrap())
            .args([name, lock])
            .args([folder.path().to_str().unwrap(), &address])
            // A worker has the engine's code there, and its start.
            .stdout(secret())
            .stderr(secret())
            .status()
            .unwrap()
    };
    for (name, _) in attempts() {
        let free = run(name, "free");
        assert!(free.success(), "{name}, without the lock: {free}");
        let locked = run(name, "locked");
        let killed = locked.signal() == Some(Signal::SYS.as_raw());
        assert!(killed || locked.code() == Some(REFUSED), "{name}: {locked}");
        assert!(!locked.core_dumped(), "{name}: {locked}");
        println!("test a worker can't {name} ... ok");
    }
}

/// The exit code that says what came of it.
fn make(attempt: Attempt, is_locked: bool, folder: &str, address: &str) -> i32 {
    let compiler = Engine::default();
    let wasm = wat::parse_str("(module (func))").unwrap();
    wasmtime_48::Module::new(&compiler, &wasm).unwrap();
    let target = Target {
        folder: folder.into(),
        address: address.to_owned(),
        compiler,
        wasm,
    };
    if is_locked {
        let memory = MEMORY as u64;
        lock_down(Sandbox::Engine { memory }).unwrap();
    }
    if attempt(&target) { 0 } else { REFUSED }
}
