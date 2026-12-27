//! Machines that are asked to end, as at an upgrade.

use std::thread;
use std::time::{Duration, Instant};

use super::Test;
use super::machines::Machines;
use super::people::People;
use super::provider::{
    AGAIN, ANSWER, ONCE, asked, begin, ends, let_through, patient_provider, program, put_all,
    wait_until_heard,
};

pub(crate) const TESTS: &[Test] = tests![
    machines_that_leave_one_by_one_lose_no_call,
    a_machine_that_is_alone_waits_for_its_calls_and_begins_none,
    a_machine_leaves_in_the_end_whatever_is_under_way,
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
