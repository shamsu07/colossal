//! Machines that agree on everything they ever said, whatever happens to them.

use std::env;
use std::time::{Duration, Instant};

use colossal_core::{BoundaryId, Command, Digest, Name};
use sha2::{Digest as _, Sha256};

use super::machine::CHANGES;
use super::machines::Machines;
use super::people::{People, ask_one};
use super::wire::{Outcome, Wish};

/// Two machines that are there go on after an election, which takes one to two seconds. This leaves
/// room for another one and for a busy computer.
const STILL: Duration = Duration::from_secs(10);

/// A variable for a run that is longer or other than usual.
fn setting(name: &str, usual: u64) -> u64 {
    env::var(name).map_or(usual, |value| value.parse().unwrap())
}

#[test]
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
#[test]
fn nothing_is_lost_or_done_twice_when_machines_die_and_freeze() {
    let seconds = setting("COLOSSAL_SECONDS", 15);
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, setting("COLOSSAL_SEED", 1));
    let end = Instant::now() + Duration::from_secs(seconds);
    let mut next_fault = Instant::now() + Duration::from_secs(1);
    let mut next_repair: [Option<Instant>; 3] = [None; 3];
    let mut faults = 0;
    while Instant::now() < end {
        people.make_boundaries(&mut machines, 20);
        people.go_on(&mut machines, Duration::from_millis(20));
        let now = Instant::now();
        if now >= next_fault {
            next_fault = now + people.time_between(500, 4_000);
            if let Some(id) = people.choose(&machines.awake()) {
                faults += 1;
                if people.choose(&[0, 0, 1]) == Some(1) {
                    machines.freeze(id, true);
                } else {
                    machines.kill(id);
                }
                people.has_happened();
                next_repair[usize::from(id) - 1] = Some(now + people.time_between(10, 5_000));
            }
        }
        for (id, repair) in (1..).zip(&mut next_repair) {
            if repair.take_if(|at| now >= *at).is_some() {
                repair_one(&mut machines, id);
                people.has_happened();
            }
        }
    }
    for id in machines.all() {
        repair_one(&mut machines, id);
    }
    people.has_happened();
    people.wait(&mut machines);
    println!("{faults} faults, at most {:?} still", people.longest_wait);
    assert!(people.longest_wait < STILL);
    people.check_boundaries(&mut machines);
}

fn repair_one(machines: &mut Machines, id: u16) {
    if machines.is_frozen(id) {
        machines.freeze(id, false);
    } else if !machines.is_running(id) {
        machines.begin(id);
    }
}

#[test]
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
        start: Digest([0; 32]),
        text,
    };
    (command, hash)
}

#[test]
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

#[test]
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
