//! What keeps a machine from starting.

use std::net::TcpListener;
use std::sync::mpsc::channel;
use std::thread;

use colossal::server::{Cluster, Error, Server, Setup};

use super::machines::{Machines, PATIENCE};
use super::people::People;
use super::{Test, machine};

pub(crate) const TESTS: &[Test] = tests![
    a_directory_has_one_server,
    a_machine_that_cant_listen_says_where,
];

/// Why no server starts with this.
fn refusal(setup: Setup) -> Error {
    let (said, says) = channel();
    thread::spawn(move || said.send(Server::open(setup).err()));
    says.recv_timeout(PATIENCE).unwrap().unwrap()
}

fn a_directory_has_one_server() {
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    let setup = machine::setup(machines.root(), 1);
    let directory = setup.directory.clone();
    let refused = refusal(setup);
    assert!(
        matches!(&refused, Error::InUse { directory: it } if *it == directory),
        "{refused}"
    );
    people.make_boundaries(&mut machines, 1);
    people.wait(&mut machines);
    // Whoever comes after one that was killed needn't wait for it.
    machines.kill(1);
    machines.begin(1);
}

fn a_machine_that_cant_listen_says_where() {
    let mut machines = Machines::start(3);
    machines.kill(1);
    let port = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = port.local_addr().unwrap();
    let setup = || machine::setup(machines.root(), 1);

    let mut for_machines = setup();
    let Cluster::Together { listen, .. } = &mut for_machines.cluster else {
        panic!("a machine without others");
    };
    *listen = taken;
    let mut for_people = setup();
    for_people.door.as_mut().unwrap().address = taken;
    for setup in [for_machines, for_people] {
        let refused = refusal(setup);
        assert!(
            matches!(refused, Error::Listen { address, .. } if address == taken),
            "{refused}"
        );
    }
}
