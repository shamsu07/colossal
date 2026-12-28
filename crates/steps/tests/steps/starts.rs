//! The starts of programs: made once, kept in files, and checked before they are used.

use std::fs::{self, File};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::time::Instant;

use colossal_core::{BoundaryId, Build, Digest, Micros, Run};
use colossal_node::Ran;
use colossal_steps::Fault;
use colossal_steps::testing::HOME;

use crate::site::{ADAPTER, ENGINE, Site};
use crate::{MARK, Test};

/// A program's start in these tests takes this much.
const START: u64 = 2 << 16;

pub(crate) const TESTS: &[Test] = &[
    (
        "a_program_that_does_not_load_says_why",
        a_program_that_does_not_load_says_why,
    ),
    (
        "a_step_says_that_its_program_no_longer_loads",
        a_step_says_that_its_program_no_longer_loads,
    ),
    (
        "a_start_is_made_once_on_a_machine",
        a_start_is_made_once_on_a_machine,
    ),
    (
        "a_start_that_is_lost_or_damaged_is_made_again",
        a_start_that_is_lost_or_damaged_is_made_again,
    ),
    (
        "a_program_is_not_blamed_for_a_start_that_was_damaged",
        a_program_is_not_blamed_for_a_start_that_was_damaged,
    ),
    (
        "a_program_that_begins_otherwise_than_it_did_is_not_run",
        a_program_that_begins_otherwise_than_it_did_is_not_run,
    ),
    (
        "another_engine_makes_its_own_start_and_says_which",
        another_engine_makes_its_own_start_and_says_which,
    ),
    (
        "a_start_at_hand_is_used_only_while_the_row_says_the_same",
        a_start_at_hand_is_used_only_while_the_row_says_the_same,
    ),
    (
        "a_turn_that_another_engine_runs_otherwise_has_diverged",
        a_turn_that_another_engine_runs_otherwise_has_diverged,
    ),
    (
        "a_job_that_waits_for_its_start_holds_up_no_other",
        a_job_that_waits_for_its_start_holds_up_no_other,
    ),
    (
        "too_many_jobs_for_one_start_are_turned_away",
        too_many_jobs_for_one_start_are_turned_away,
    ),
    (
        "a_program_is_not_blamed_when_no_worker_can_load_it",
        a_program_is_not_blamed_when_no_worker_can_load_it,
    ),
    (
        "programs_that_never_load_hold_up_nobody",
        programs_that_never_load_hold_up_nobody,
    ),
    (
        "the_starts_that_were_used_least_go",
        the_starts_that_were_used_least_go,
    ),
];

fn a_program_that_does_not_load_says_why() {
    let mut site = Site::new();
    match site.prepare("!line 3: not fine") {
        Err(Fault::Program(why)) => assert_eq!(why, "!line 3: not fine"),
        other => panic!("{other:?}"),
    }
    assert!(site.files().is_empty());
}

fn a_step_says_that_its_program_no_longer_loads() {
    let mut site = Site::new();
    let program = site.add(&format!(" {MARK}"));
    let (_, run) = site.agent(1, &program);
    assert!(matches!(site.run(&run).ran, Ran::Step { .. }));
    // This one refuses a program that begins with a space.
    let engine = ENGINE.replace("(i32.const 33)", "(i32.const 32)");
    assert_ne!(engine, ENGINE);
    site.upgrade(&engine, ADAPTER);
    let done = site.run(&run);
    assert_eq!(done.ran, Ran::NotLoaded);
    assert_eq!(done.log.trouble, Some(format!(" {MARK}")));
}

fn a_program_is_not_blamed_when_no_worker_can_load_it() {
    let mut site = Site::new();
    let program = site.add(MARK);
    let (_, run) = site.agent(1, &program);
    site.restart_with_nothing();
    let done = site.run(&run);
    assert_eq!(done.ran, Ran::NotRun);
    assert_eq!(done.log.trouble, Some(Fault::NoWorker.to_string()));
    site.restart();
    assert!(matches!(site.run(&run).ran, Ran::Step { .. }));
}

fn inode(site: &Site) -> u64 {
    fs::metadata(&site.files()[0]).unwrap().ino()
}

fn a_start_is_made_once_on_a_machine() {
    let mut site = Site::new();
    let program = site.add(MARK);
    let made = inode(&site);
    for id in 1..3 {
        site.restart();
        let (_, run) = site.agent(id, &program);
        assert!(matches!(site.run(&run).ran, Ran::Step { .. }));
        assert_eq!(site.files().len(), 1);
        assert_eq!(inode(&site), made);
    }
}

fn a_start_that_is_lost_or_damaged_is_made_again() {
    let mut site = Site::new();
    let program = site.add(MARK);
    let file = site.files().remove(0);
    let good = fs::read(&file).unwrap();
    let mut other = good.clone();
    other[5_000] ^= 1;
    let damages: [Option<&[u8]>; 4] = [None, Some(b""), Some(&good[..1 << 16]), Some(&other)];
    for (id, damage) in (1..).zip(damages) {
        fs::remove_file(&file).unwrap();
        if let Some(bytes) = damage {
            fs::write(&file, bytes).unwrap();
        }
        // As if a process had ended while it wrote.
        fs::write(file.with_extension("9.new"), b"half").unwrap();
        site.restart();
        let (_, run) = site.agent(id, &program);
        assert!(matches!(site.run(&run).ran, Ran::Step { .. }));
        assert_eq!(site.files(), [&*file]);
        assert_eq!(fs::read(&file).unwrap(), good);
    }
}

/// Changes one byte of the only start, while programs begin from it.
fn damage(site: &Site, place: u64, byte: u8) {
    let file = File::options().write(true).open(&site.files()[0]);
    file.unwrap().write_all_at(&[byte], place).unwrap();
}

fn a_program_is_not_blamed_for_a_start_that_was_damaged() {
    // The program's text, which now says that it should break.
    let mut site = Site::new();
    let program = site.add(MARK);
    let (_, run) = site.agent(1, &program);
    site.run(&run);
    damage(&site, 1024, b'~');
    let done = site.run(&run);
    assert_eq!(done.ran, Ran::NotRun);
    assert_eq!(done.log.trouble, Some(Fault::Damaged.to_string()));
    assert!(matches!(site.run(&run).ran, Ran::Step { .. }));

    // What the first step of a turn comes to, once the second has to run it again.
    let mut site = Site::new();
    let program = site.add(&format!("&{MARK}"));
    let (_, first) = site.agent(1, &program);
    let second = site.second_step(&first, Micros(0));
    damage(&site, 600, b' ');
    assert_eq!(site.run(&second).ran, Ran::NotRun);
    let again = site.run(&second);
    assert!(matches!(again.ran, Ran::Step { .. }), "{again:?}");
}

fn a_program_that_begins_otherwise_than_it_did_is_not_run() {
    let mut site = Site::new();
    let engine = site.prepare("another program").unwrap().engine;
    let start = Digest([9; 32]);
    let program = site.world.add_program(Build { engine, start }, MARK);
    let (_, run) = site.agent(1, &program);
    let done = site.run(&run);
    assert_eq!(done.ran, Ran::NotRun);
    assert_eq!(done.log.trouble, Some(Fault::OtherStart.to_string()));
    assert_eq!(site.files().len(), 1);
}

fn build_of(ran: &Ran) -> Build {
    match ran {
        Ran::Step { build, .. } | Ran::Diverged { build } => *build,
        other => panic!("{other:?}"),
    }
}

fn another_engine_makes_its_own_start_and_says_which() {
    let mut site = Site::new();
    let old = site.prepare(MARK).unwrap();
    let program = site.add(MARK);
    let (_, run) = site.agent(1, &program);
    assert_eq!(build_of(&site.run(&run).ran), old);
    // The end of this one stays in the memory behind the program.
    let adapter = "another adapter".repeat(20);
    for (engine, adapter) in [(ENGINE, &*adapter), (&Site::other_engine(), "an adapter")] {
        site.upgrade(engine, adapter);
        let new = build_of(&site.run(&run).ran);
        assert_ne!(new.engine, old.engine);
        assert_ne!(new.start, old.start);
        site.rebuild(&run, new);
        assert_eq!(build_of(&site.run(&run).ran), new);
    }
    // A machine of the release before them still runs the program, with what it made itself.
    site.restart();
    assert_eq!(build_of(&site.run(&run).ran), old);
    assert_eq!(site.files().len(), 3);
}

fn a_start_at_hand_is_used_only_while_the_row_says_the_same() {
    let mut site = Site::new();
    let program = site.add(MARK);
    let (_, run) = site.agent(1, &program);
    let Build { engine, .. } = build_of(&site.run(&run).ran);
    let start = Digest([9; 32]);
    site.rebuild(&run, Build { engine, start });
    let done = site.run(&run);
    assert_eq!(done.ran, Ran::NotRun);
    assert_eq!(done.log.trouble, Some(Fault::OtherStart.to_string()));
}

fn a_turn_that_another_engine_runs_otherwise_has_diverged() {
    let mut site = Site::new();
    let program = site.add(&format!("&{MARK}"));
    let (_, first) = site.agent(1, &program);
    let second = site.second_step(&first, Micros(0));
    let old = build_of(&site.run(&second).ran);
    site.upgrade(&Site::other_engine(), "an adapter");
    let done = site.run(&second);
    assert!(matches!(done.ran, Ran::Diverged { .. }), "{done:?}");
    assert_ne!(build_of(&done.ran), old);
}

fn a_job_that_waits_for_its_start_holds_up_no_other() {
    let mut site = Site::new();
    let quick = site.add(MARK);
    let slow = site.add(r#"{"status":"done","effects":[]}"#);
    site.restart();
    let runs: Vec<Run> = [(1, &slow), (2, &slow), (3, &quick)]
        .map(|(id, program)| site.agent(id, program).1)
        .into();
    let tickets: Vec<_> = runs
        .iter()
        .map(|run| site.steps.start(&site.world.state, run).unwrap())
        .collect();
    // One look for each program, and the first one's disk is slow.
    let held = site.steps.take_chore().unwrap();
    assert_eq!(Some(site.wait().ticket), tickets[2]);
    assert!(site.steps.take_chore().is_none());
    site.steps.did(held.run());
    let mut both = [site.wait().ticket, site.wait().ticket].map(Some);
    both.sort_unstable();
    assert_eq!(both, tickets[..2]);
}

fn too_many_jobs_for_one_start_are_turned_away() {
    let mut site = Site::new();
    let program = site.add(MARK);
    site.restart();
    let (_, run) = site.agent(1, &program);
    let mut start = || site.steps.start(&site.world.state, &run).unwrap();
    let mut waiting = 0;
    while start().is_some() {
        waiting += 1;
        assert!(waiting <= 1_000);
    }
    assert_eq!(waiting, 1_000);
    site.steps.pump(&site.world.state).unwrap();
    // There is work for the caller, so it must not sleep.
    assert!(site.steps.due() <= Instant::now());
    site.wait();
    assert!(site.steps.start(&site.world.state, &run).unwrap().is_some());
}

fn programs_that_never_load_hold_up_nobody() {
    let mut site = Site::new();
    let program = site.add(MARK);
    let (_, run) = site.agent(1, &program);
    // From more boundaries of one client than there are workers for.
    for number in 0..8 {
        let boundary = BoundaryId(HOME.0 + 1 + number);
        let text = format!("%{number}");
        site.steps
            .prepare(&site.world.state, boundary, text)
            .unwrap();
    }
    site.do_chores();
    site.steps.pump(&site.world.state).unwrap();
    assert!(site.steps.has_room(), "no step begins for 10 seconds");
    assert!(matches!(site.run(&run).ran, Ran::Step { .. }));
    // It is done before any of the others, whose time isn't up yet.
    site.add("a program of another client");
}

fn the_starts_that_were_used_least_go() {
    let mut site = Site::with_room(2 * START);
    let program = |number: u32| format!(r#"{{"status":"done","effects":[],"result":{number}}}"#);
    let first = site.add(&program(1));
    let (_, run) = site.agent(1, &first);
    site.run(&run);
    let first_file = site.files();
    let second = site.add(&program(2));
    let both_files = site.files();
    // From the start that is open already. Now the second is the one that was used least.
    site.run(&run);
    site.add(&program(3));
    site.do_chores();
    let files = site.files();
    assert_eq!(files.len(), 2);
    let stayed: Vec<_> = both_files.iter().filter(|it| files.contains(it)).collect();
    assert_eq!(stayed, first_file.iter().collect::<Vec<_>>());
    // It is made again when somebody needs it.
    let (_, run) = site.agent(2, &second);
    assert!(matches!(site.run(&run).ran, Ran::Step { .. }));
}
