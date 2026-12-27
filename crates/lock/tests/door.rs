//! What a door can do once it is locked down: take connections, and begin none. Started with an
//! attempt's name, this program makes it, with a bound socket as its stdout. Otherwise it runs all of
//! them. Each is also made without the lock, where it has to succeed: otherwise it would prove
//! nothing.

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

/// With whether a locked door may do it.
const ATTEMPTS: &[(&str, bool, Attempt)] = &[
    ("take a connection", true, |_| socket().accept().is_ok()),
    ("connect out", false, |to| TcpStream::connect(to).is_ok()),
    ("take another port", false, |_| {
        TcpListener::bind("127.0.0.1:0").is_ok()
    }),
    ("read a file", false, |_| {
        std::fs::read("/etc/hosts").is_ok()
    }),
    #[cfg(target_os = "linux")]
    ("connect out with a socket that it has", false, |to| {
        let (stream, _) = socket().accept().unwrap();
        rustix::net::connect_unspec(&stream).is_ok() && rustix::net::connect(&stream, &to).is_ok()
    }),
    #[cfg(target_os = "linux")]
    ("connect out by sending", false, |to| {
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
    let [name, locked, address] = &*arguments else {
        return run_all();
    };
    if locked == "locked" {
        lock_down(Sandbox::Door).unwrap();
    }
    let attempts = ATTEMPTS.iter().find(|(other, _, _)| other == name);
    let (_, _, attempt) = attempts.unwrap();
    let address = address.parse().unwrap();
    process::exit(if attempt(address) { 0 } else { REFUSED });
}

fn run_all() {
    let elsewhere = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = elsewhere.local_addr().unwrap().to_string();
    for (name, may, _) in ATTEMPTS {
        for (lock, right) in [("locked", *may), ("open", true)] {
            let socket = TcpListener::bind("127.0.0.1:0").unwrap();
            let _visitor = TcpStream::connect(socket.local_addr().unwrap()).unwrap();
            let status = Command::new(env::current_exe().unwrap())
                .args([name, lock, &*address])
                .stdout(Stdio::from(OwnedFd::from(socket)))
                .status()
                .unwrap();
            let right = if right { 0 } else { REFUSED };
            assert_eq!(status.code(), Some(right), "{name}, {lock}");
        }
        println!("{name}: ok");
    }
}
