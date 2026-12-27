//! Machines that agree on everything they ever said, whatever happens to them.

use std::time::{Duration, Instant};

use colossal_core::{BoundaryId, Build, Command, Digest, Name};
use sha2::{Digest as _, Sha256};

use super::faults::{Faults, setting};
use super::machine::CHANGES;
use super::machines::Machines;
use super::people::{People, ask_one};
use super::wire::{Outcome, Wish};
use super::{Needs, Test};

pub(crate) const TESTS: &[Test] = &[
    (
        "a_machine_alone_forgets_nothing",
        Needs::Nothing,
        a_machine_alone_forgets_nothing,
    ),
    (
        "nothing_is_lost_or_done_twice_when_machines_die_and_freeze",
        Needs::Nothing,
        nothing_is_lost_or_done_twice_when_machines_die_and_freeze,
    ),
    (
        "another_machine_leads_soon_after_the_leader_dies",
        Needs::Nothing,
        another_machine_leads_soon_after_the_leader_dies,
    ),
    (
        "a_program_of_16_mb_reaches_every_machine_as_one_record",
        Needs::Nothing,
        a_program_of_16_mb_reaches_every_machine_as_one_record,
    ),
    (
        "a_machine_that_was_away_for_long_gets_a_copy",
        Needs::Nothing,
        a_machine_that_was_away_for_long_gets_a_copy,
    ),
];

/// Two machines that are there go on after an election, which takes one to two seconds. This leaves
/// room for another one and for a busy computer.
pub(crate) const STILL: Duration = Duration::from_secs(10);

fn a_machine_alone_forgets_nothing() {
    let mut machines = Machines::start(1);
    let mut people = People::new(&mut machines, 1);
    for _ in 0..3 {
        let end = Instant::now() + Duration::from_millis(500);
        while Instant::now() < end {
            people.make_boundaries(&mut machines, 20);
            people.go_on(&mut machines, Duration::from_millis(10));
        }
        machines.kill(1);
        machines.begin(1);
    }
    people.wait(&mut machines);
    people.check_boundaries(&mut machines);
}

/// `COLOSSAL_SECONDS=3600` runs it for an hour, and `COLOSSAL_SEED` changes what happens when.
fn nothing_is_lost_or_done_twice_when_machines_die_and_freeze() {
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, setting("COLOSSAL_SEED", 1));
    let seconds = Duration::from_secs(setting("COLOSSAL_SECONDS", 15));
    let mut faults = Faults::new(seconds);
    while faults.go_on(&mut machines, &mut people) {
        people.make_boundaries(&mut machines, 20);
        people.go_on(&mut machines, Duration::from_millis(20));
    }
    people.wait(&mut machines);
    println!("{faults}, at most {:?} still", people.longest_wait);
    assert!(people.longest_wait < STILL);
    people.check_boundaries(&mut machines);
}

fn another_machine_leads_soon_after_the_leader_dies() {
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    // One of them leads at first, and whoever follows it may be killed next.
    for id in machines.all() {
        people.longest_wait = Duration::ZERO;
        machines.kill(id);
        people.has_happened();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(4) {
            people.make_boundaries(&mut machines, 20);
            people.go_on(&mut machines, Duration::from_millis(1));
        }
        println!("without machine {id}: {:?}", people.longest_wait);
        assert!(people.longest_wait < STILL);
        machines.begin(id);
        people.wait(&mut machines);
        // The next election shouldn't have to wait until this one has caught up.
        ask_one(&mut machines, id, || Wish::HashProgram(0));
    }
    people.check_boundaries(&mut machines);
}

fn program(size: usize, first: u8) -> (Command, [u8; 32]) {
    let mut text = vec![7; size];
    text[0] = first;
    let hash = Sha256::digest(&text).into();
    let command = Command::PutProgram {
        boundary: BoundaryId::OUTERMOST,
        name: Name(format!("program {first}")),
        build: Build {
            engine: Digest([0; 32]),
            start: Digest([0; 32]),
        },
        text,
    };
    (command, hash)
}

fn a_program_of_16_mb_reaches_every_machine_as_one_record() {
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    let (command, hash) = program(16 << 20, 0);
    let request = people.ask(&mut machines, command);
    people.wait(&mut machines);
    let record = people.record(request);
    for id in machines.all() {
        let found = ask_one(&mut machines, id, || Wish::HashProgram(record));
        assert_eq!(found, Outcome::Hash(Some(hash)));
    }
}

fn a_machine_that_was_away_for_long_gets_a_copy() {
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    machines.kill(3);
    let mut programs = Vec::new();
    // More than the others can take without checkpoints, so that they trim their logs.
    let count = u8::try_from(CHANGES >> 20).unwrap() + 8;
    for first in 0..count {
        let (command, hash) = program(1 << 20, first);
        programs.push((people.ask(&mut machines, command), hash));
        people.wait(&mut machines);
    }
    machines.begin(3);
    for (request, hash) in programs {
        let record = people.record(request);
        let found = ask_one(&mut machines, 3, || Wish::HashProgram(record));
        assert_eq!(found, Outcome::Hash(Some(hash)));
    }
}
