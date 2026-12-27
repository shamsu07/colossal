//! Ports for the machines of tests. Those in `tests/commands` use this file too.

use std::fs::{self, File};
use std::net::TcpStream;

/// Ports that no other test takes as long as this is there, even while the machines are down.
pub(crate) struct Ports {
    first: u16,
    _lock: File,
}

impl Ports {
    /// Those of the machines, and as many of their doors.
    const COUNT: u16 = 10;
    /// The most machines of a test.
    const MACHINES: u16 = Self::COUNT / 2;

    /// They are below those that a system gives to connections, or one of them could take a port
    /// while its machine is down.
    pub(crate) fn new() -> Self {
        let locks = std::env::temp_dir().join("colossal-test-ports");
        fs::create_dir_all(&locks).unwrap();
        for first in (20_000..32_000).step_by(usize::from(Self::COUNT)) {
            let lock = File::create(locks.join(first.to_string())).unwrap();
            // To listen there would show it too, but on a Mac a program that starts at that moment gets
            // the socket as well, and keeps the port.
            let is_free = |port| TcpStream::connect(("127.0.0.1", port)).is_err();
            // Something that is no test may listen there too.
            if lock.try_lock().is_ok() && (first..first + Self::COUNT).all(is_free) {
                return Self { first, _lock: lock };
            }
        }
        panic!("no ports are left");
    }

    /// So many addresses from this port on, one to a line.
    pub(crate) fn addresses(first: u16, count: u16) -> String {
        assert!(count <= Self::MACHINES);
        let ports = first..first + count;
        let lines: Vec<_> = ports.map(|port| format!("127.0.0.1:{port}")).collect();
        lines.join("\n")
    }

    /// That of the first machine.
    pub(crate) fn first(&self) -> u16 {
        self.first
    }

    /// That of its door.
    pub(crate) fn first_door(&self) -> u16 {
        self.first + Self::MACHINES
    }
}
