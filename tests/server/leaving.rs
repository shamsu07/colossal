//! How machines end: asked to, as at an upgrade, or killed.

use std::os::unix::process::CommandExt as _;
use std::process::Command;
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use colossal::server::{Error, Server};
use rustix::process::test_kill_process;

use super::agents::{COUNTS, PROGRAM, Told, heard, put_program, tell};
use super::machines::{Child, Machines, PATIENCE};
use super::people::People;
use super::provider::{
    AGAIN, ANSWER, ONCE, asked, begin, ends, let_through, patient_provider, program, put_all,
    wait_until_heard,
};
use super::{Test, machine};

pub(crate) const TESTS: &[Test] = tests![
    machines_that_leave_one_by_one_lose_no_call,
    a_machine_that_is_alone_waits_for_its_calls_and_begins_none,
    a_machine_leaves_in_the_end_whatever_is_under_way,
    an_idle_worker_ends_with_a_machine_that_is_killed,
    a_directory_has_one_server,
];

/// How long a provider lets a machine wait that is to leave.
const WHILE: Duration = Duration::from_millis(1_500);

fn machines_that_leave_one_by_one_lose_no_call() {
    let (provider, gate) = patient_provider();
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    for id in machines.all() {
        for _ in 0..10 {
            begin(&mut machines, &mut people, &mut agents, ONCE);
        }
        people.wait(&mut machines);
        wait_until_heard(&provider, agents.len());
        machines.dismiss(id);
        thread::sleep(WHILE);
        let_through(&gate, 10);
        machines.see_off(id);
        machines.begin(id);
    }
    // Nobody says that a call is unknown.
    let ends = ends(&mut machines, &mut people, &agents);
    assert_eq!(ends, [ANSWER; 30]);
}

fn a_machine_that_is_alone_waits_for_its_calls_and_begins_none() {
    let (provider, gate) = patient_provider();
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    let mut agents = Vec::new();
    begin(&mut machines, &mut people, &mut agents, ONCE);
    begin(&mut machines, &mut people, &mut agents, AGAIN);
    wait_until_heard(&provider, 2);
    machines.dismiss(1);
    thread::sleep(WHILE);
    begin(&mut machines, &mut people, &mut agents, ONCE);
    people.go_on(&mut machines, WHILE);
    assert_eq!((people.open_count(), provider.heard().len()), (1, 2));
    let_through(&gate, 3);
    machines.see_off(1);
    machines.begin(1);
    assert_eq!(ends(&mut machines, &mut people, &agents), [ANSWER; 3]);
    assert!(asked(&provider).values().all(|times| *times == 1));
}

fn a_machine_leaves_in_the_end_whatever_is_under_way() {
    let (provider, _gate) = patient_provider();
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    // This one may take an hour.
    begin(&mut machines, &mut people, &mut Vec::new(), AGAIN);
    wait_until_heard(&provider, 1);
    let start = Instant::now();
    machines.dismiss(1);
    thread::sleep(Duration::from_secs(10));
    machines.dismiss(1);
    machines.see_off(1);
    let took = start.elapsed().as_secs();
    assert!((19..29).contains(&took), "{took} s");
}

fn an_idle_worker_ends_with_a_machine_that_is_killed() {
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_program(&mut machines, &mut people, PROGRAM, COUNTS);
    let mut told = Told::new();
    tell(&mut machines, &mut people, &mut told, 0);
    people.wait(&mut machines);
    heard(&mut machines, &people, &told);
    let worker = machines.child(1, Child::Worker).unwrap();
    // Without anyone else in the group the system itself would end a worker that is stopped.
    let group = machines.group(1).as_raw_nonzero().get();
    let mut other = Command::new("sleep")
        .arg("120")
        .process_group(group)
        .spawn()
        .unwrap();
    machines.kill_alone(1);
    let start = Instant::now();
    while test_kill_process(worker).is_ok() {
        assert!(start.elapsed() < PATIENCE, "it is still there");
        thread::sleep(Duration::from_millis(10));
    }
    other.kill().unwrap();
    other.wait().unwrap();
}

fn a_directory_has_one_server() {
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    let setup = machine::setup(machines.root(), 1);
    let directory = setup.directory.clone();
    let (said, says) = channel();
    thread::spawn(move || said.send(Server::open(setup).err()));
    let refused = says.recv_timeout(PATIENCE).unwrap().unwrap();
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
