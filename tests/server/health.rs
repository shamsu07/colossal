//! Machines that can't do a leader's work, though they run.

use std::thread;
use std::time::{Duration, Instant};

use colossal_core::{
    BoundaryChange, BoundaryId, Build, Command, Digest, Limits, Name, RecordNumber,
};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng as _, SeedableRng as _};

use super::Test;
use super::agents::{COUNTS, PROGRAM, Told, heard, put_program, tell};
use super::machines::{Child, Machines, PATIENCE};
use super::people::People;
use super::provider::{AGAIN, ANSWER, ONCE, asked, begin, ends, program, put_all, slow_provider};

pub(crate) const TESTS: &[Test] = tests![
    a_machine_whose_workers_fail_leaves_the_lead_to_another,
    nothing_new_begins_while_most_disks_are_full,
    calls_wait_while_the_disk_is_full,
    whoever_deletes_something_makes_room_for_new_work,
];

/// Nothing is enough for this machine.
pub(crate) const FULL: (u64, u8) = (1 << 40, 100);
const PLENTY: (u64, u8) = (1 << 40, 0);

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
        machines.begin_again(full, FULL);
    }
    let start = Instant::now();
    while people.turned_away == 0 {
        assert!(start.elapsed() < PATIENCE, "all of it was accepted");
        if people.open_count() == 0 {
            tell(&mut machines, &mut people, &mut told, 0);
        }
        people.go_on(&mut machines, Duration::from_millis(50));
    }
    machines.begin_again(1, PLENTY);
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
    machines.begin_again(1, FULL);
    begin(&mut machines, &mut people, &mut agents, ONCE);
    let start = Instant::now();
    while people.turned_away < 20 {
        assert!(start.elapsed() < PATIENCE, "it was accepted");
        people.go_on(&mut machines, Duration::from_millis(50));
    }
    assert_eq!(provider.heard().len(), 0);
    machines.begin_again(1, PLENTY);
    assert_eq!(ends(&mut machines, &mut people, &agents), [ANSWER; 5]);
    assert!(asked(&provider).values().all(|times| *times == 1));
}

fn whoever_deletes_something_makes_room_for_new_work() {
    const MOST: u64 = 700 << 20;
    let mut machines = Machines::start(3);
    for id in machines.all() {
        machines.begin_again(id, (MOST, 10));
    }
    let mut people = People::new(&mut machines, 1);
    let make = |name: &str| Command::MakeBoundary {
        parent: BoundaryId::OUTERMOST,
        name: name.into(),
        limits: Limits::NONE,
    };
    let large = people.ask(&mut machines, make("large"));
    people.wait(&mut machines);
    let large = BoundaryId::made_by(RecordNumber(people.record(large)), 0);
    let mut noise = ChaCha20Rng::seed_from_u64(1);
    let mut count = 0;
    let mut start = Instant::now();
    let mut full = start;
    // History goes first and makes room again, so being turned away once isn't enough.
    while full.elapsed() < Duration::from_secs(15) {
        if people.open_count() == 0 {
            start = Instant::now();
            people.turned_away = 0;
            count += 1;
            assert!(count < 100, "that is more than there is room for");
            let mut text = vec![0; 7 << 20];
            noise.fill_bytes(&mut text);
            // What stays lies between what goes, so the file can't get shorter.
            let boundary = if count % 4 == 0 {
                BoundaryId::OUTERMOST
            } else {
                large
            };
            people.ask(&mut machines, put(boundary, count, text));
        }
        if people.turned_away == 0 {
            assert!(
                start.elapsed() < PATIENCE,
                "a program is neither accepted nor turned away"
            );
            full = Instant::now();
        }
        people.go_on(&mut machines, Duration::from_millis(50));
    }
    people.give_up();
    println!("{count} programs of 7 MB fill the disks");
    let full: Vec<_> = machines.all().map(|id| history(&machines, id)).collect();
    // A third of the space is as much as four files, and at least two machines were full.
    assert!(
        full.iter().filter(|files| **files <= 2).count() >= 2,
        "{full:?} files"
    );

    people.ask(&mut machines, make("new"));
    people.go_on(&mut machines, Duration::from_secs(2));
    assert_eq!(people.open_count(), 1);
    let change = BoundaryChange::Delete;
    people.ask(&mut machines, Command::Boundary { id: large, change });
    people.wait(&mut machines);
}

fn put(boundary: BoundaryId, number: u32, text: Vec<u8>) -> Command {
    let digest = Digest([0; 32]);
    Command::PutProgram {
        boundary,
        name: Name(number.to_string()),
        build: Build {
            engine: digest,
            start: digest,
        },
        text,
    }
}

/// How many files a machine has with what its log no longer needs.
fn history(machines: &Machines, id: u16) -> usize {
    let archive = machines.data(id).join("journal.archive/0");
    archive.read_dir().unwrap().count()
}
