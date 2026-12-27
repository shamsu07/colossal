//! Machines that can't do a leader's work, though they run.

use std::thread;
use std::time::{Duration, Instant};

use super::Test;
use super::agents::{COUNTS, PROGRAM, Told, heard, put_program, tell};
use super::machines::{Child, Machines, PATIENCE};
use super::people::People;
use super::provider::{AGAIN, ANSWER, ONCE, asked, begin, ends, program, put_all, slow_provider};

pub(crate) const TESTS: &[Test] = tests![
    a_machine_whose_workers_fail_leaves_the_lead_to_another,
    nothing_new_begins_while_most_disks_are_full,
    calls_wait_while_the_disk_is_full,
];

fn a_machine_whose_workers_fail_leaves_the_lead_to_another() {
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    put_program(&mut machines, &mut people, PROGRAM, COUNTS);
    let mut told = Told::new();
    // One of the two didn't lead before.
    for fit in [1, 2] {
        let others: Vec<_> = machines.all().filter(|id| *id != fit).collect();
        for id in &others {
            machines.forbid_workers(*id);
            while machines.kill_child(*id, Child::Worker) {}
        }
        for agent in 0..10 {
            tell(&mut machines, &mut people, &mut told, agent);
        }
        people.wait(&mut machines);
        heard(&mut machines, &people, &told);
        for id in others {
            machines.allow_workers(id);
        }
    }
}

fn nothing_new_begins_while_most_disks_are_full() {
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    put_program(&mut machines, &mut people, PROGRAM, COUNTS);
    let mut told = Told::new();
    for full in [1, 2] {
        // The other two are enough.
        tell(&mut machines, &mut people, &mut told, 0);
        people.wait(&mut machines);
        heard(&mut machines, &people, &told);
        machines.begin_again(full, true);
    }
    let start = Instant::now();
    while people.turned_away == 0 {
        assert!(start.elapsed() < PATIENCE, "all of it was accepted");
        if people.open_count() == 0 {
            tell(&mut machines, &mut people, &mut told, 0);
        }
        people.go_on(&mut machines, Duration::from_millis(50));
    }
    machines.begin_again(1, false);
    people.wait(&mut machines);
    heard(&mut machines, &people, &told);
}

fn calls_wait_while_the_disk_is_full() {
    let provider = slow_provider();
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    put_all(&mut machines, &mut people, &provider, |it| program(it, ""));
    machines.forbid_gateways();
    let mut agents = Vec::new();
    for name in [ONCE, AGAIN, ONCE, AGAIN] {
        begin(&mut machines, &mut people, &mut agents, name);
    }
    people.wait(&mut machines);
    // Their calls are there by then, and only a gateway is missing.
    thread::sleep(Duration::from_millis(1_500));
    machines.allow_gateways();
    machines.begin_again(1, true);
    begin(&mut machines, &mut people, &mut agents, ONCE);
    let start = Instant::now();
    while people.turned_away < 20 {
        assert!(start.elapsed() < PATIENCE, "it was accepted");
        people.go_on(&mut machines, Duration::from_millis(50));
    }
    assert_eq!(provider.heard().len(), 0);
    machines.begin_again(1, false);
    assert_eq!(ends(&mut machines, &mut people, &agents), [ANSWER; 5]);
    assert!(asked(&provider).values().all(|times| *times == 1));
}
