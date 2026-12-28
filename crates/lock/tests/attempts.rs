//! What a door and a gateway can do once they are locked down: a door takes connections and begins none,
//! and a gateway the other way round. Started with an attempt's name, this program makes it, with a
//! bound socket as its stdout. Otherwise it runs all of them. Each is also made without a lock, where
//! it has to succeed: otherwise it would prove nothing.
//!
//! What takes `unsafe` is in the tests of `crates/loader`.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::env;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::process::{self, Command, Stdio};

use colossal_lock::{Sandbox, lock_down};
use rustix::stdio::stdout;

const REFUSED: i32 = 42;

/// Says whether it got what it wanted. The address is one that takes connections.
type Attempt = fn(SocketAddr) -> bool;

/// With the locks under which it is made, and whether they allow it.
type Locks = &'static [(Sandbox, bool)];

const NEITHER: Locks = &[(Sandbox::Door, false), (Sandbox::Gateway, false)];

const ATTEMPTS: &[(&str, Locks, Attempt)] = &[
    ("take a connection", &[(Sandbox::Door, true)], |_| {
        socket().accept().is_ok()
    }),
    // On macOS it could, but has no socket for it.
    #[cfg(target_os = "linux")]
    (
        "take a connection as a gateway",
        &[(Sandbox::Gateway, false)],
        |_| socket().accept().is_ok(),
    ),
    (
        "connect out",
        &[(Sandbox::Door, false), (Sandbox::Gateway, true)],
        |to| TcpStream::connect(to).is_ok(),
    ),
    ("take another port", NEITHER, |_| {
        TcpListener::bind("127.0.0.1:0").is_ok()
    }),
    ("read a file", NEITHER, |_| {
        std::fs::read("/etc/passwd").is_ok()
    }),
    ("start a program", NEITHER, |_| {
        Command::new("/usr/bin/true").status().is_ok()
    }),
    #[cfg(target_os = "linux")]
    (
        "connect out with a socket that it has",
        &[(Sandbox::Door, false)],
        |to| {
            let (stream, _) = socket().accept().unwrap();
            rustix::net::connect_unspec(&stream).is_ok()
                && rustix::net::connect(&stream, &to).is_ok()
        },
    ),
    #[cfg(target_os = "linux")]
    ("connect out by sending", &[(Sandbox::Door, false)], |to| {
        use rustix::net::{SendFlags, connect_unspec, sendto};

        let (stream, _) = socket().accept().unwrap();
        // It fails without the lock too, if the system doesn't let connections begin with data.
        let _ = connect_unspec(&stream);
        let sent = sendto(&stream, b"x", SendFlags::from_bits_retain(0x2000_0000), &to);
        sent != Err(rustix::io::Errno::PERM)
    }),
];

fn socket() -> TcpListener {
    TcpListener::from(stdout().try_clone_to_owned().unwrap())
}

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let [name, lock, address] = &*arguments else {
        return run_all();
    };
    let attempts = ATTEMPTS.iter().find(|(other, _, _)| other == name);
    let (_, locks, attempt) = attempts.unwrap();
    if let Some((sandbox, _)) = locks.iter().find(|(sandbox, _)| name_of(*sandbox) == *lock) {
        lock_down(*sandbox).unwrap();
    }
    let address = address.parse().unwrap();
    process::exit(if attempt(address) { 0 } else { REFUSED });
}

fn name_of(sandbox: Sandbox) -> String {
    format!("{sandbox:?}")
}

fn run_all() {
    let elsewhere = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = elsewhere.local_addr().unwrap().to_string();
    for (name, locks, _) in ATTEMPTS {
        let locked = locks.iter().map(|(sandbox, may)| (name_of(*sandbox), *may));
        for (lock, may) in locked.chain([("no lock".to_owned(), true)]) {
            let socket = TcpListener::bind("127.0.0.1:0").unwrap();
            let _visitor = TcpStream::connect(socket.local_addr().unwrap()).unwrap();
            let status = Command::new(env::current_exe().unwrap())
                .args([name, &*lock, &*address])
                .stdout(Stdio::from(OwnedFd::from(socket)))
                .status()
                .unwrap();
            let right = if may { 0 } else { REFUSED };
            assert_eq!(status.code(), Some(right), "{name}, {lock}");
        }
        println!("{name}: ok");
    }
}
