//! What a step gets and gives.

use std::fs::File;
use std::io::Write;
use std::os::unix::fs::FileExt;

use colossal_core::{Digest, Effect, Micros, Seed, Time};
use colossal_worker::{Asked, Crash, Done, End, Input, Start, Status, Task, Turn, digest};

use crate::world::{FIRST, SECOND, World, engine, input, job, ran, start, turn};

#[test]
fn a_step_comes_to_what_the_engine_says() {
    let mut world = World::new(2);
    let done = world.step(1, turn(&[], &["c"]));
    assert!(done.ran > Micros(0));
    let ran = ran(done);
    assert_eq!(ran.events, 1);
    assert_eq!(ran.digest, digest(&[FIRST.to_owned()]));
    assert_eq!(ran.outcome.status, Status::Open);
    let cancel = Effect::Cancel { tag: "1".into() };
    assert_eq!(ran.outcome.asked, [Asked::Effect(cancel)]);
}

#[test]
fn every_step_begins_from_the_start_and_runs_its_turn_again() {
    let mut world = World::new(1);
    for _ in 0..3 {
        let first = ran(world.step(1, turn(&[], &["c"])));
        assert_eq!(first.digest, digest(&[FIRST.to_owned()]));
        let second = ran(world.step(1, turn(&[("c", FIRST)], &["c"])));
        assert_eq!(second.digest, digest(&[SECOND.to_owned()]));
    }
}

#[test]
fn a_turn_that_comes_to_something_else_is_noticed() {
    let mut world = World::new(1);
    let past = [("c", FIRST), ("c", FIRST), ("c", FIRST)];
    match world.step(1, turn(&past, &["c"])).end {
        End::Diverged { step, outcomes } => {
            assert_eq!(step, 1);
            assert_eq!(outcomes, [SECOND.to_owned()]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn events_go_in_one_by_one_until_the_turn_ends() {
    let mut world = World::new(1);
    let done = r#"{"status":"done","result":7,"effects":[]}"#;
    let ran = ran(world.step(1, turn(&[], &["c", "c", done, "c"])));
    assert_eq!(ran.events, 3);
    assert_eq!(ran.outcome.asked.len(), 2);
    assert_eq!(ran.outcome.status, Status::Done(Some("7".to_owned())));
}

#[test]
fn time_and_random_numbers_come_from_the_step() {
    let mut world = World::new(1);
    let mut step = |time, seed| {
        let next = Input {
            time: Time(time),
            seed: Seed([seed; 32]),
            events: vec!["n".to_owned()],
        };
        let past = Vec::new();
        ran(world.step(1, Task::Run(Turn { past, next }))).digest
    };
    assert_eq!(step(1, 1), step(1, 1));
    assert_ne!(step(1, 1), step(2, 1));
    let seeds: Vec<_> = (0..8).map(|seed| step(1, seed)).collect();
    assert!(seeds.iter().any(|digest| *digest != seeds[0]));
}

/// The tags of the cancels that a step asked for.
fn tags(done: Done) -> Vec<String> {
    let asked = ran(done).outcome.asked.into_iter();
    asked
        .map(|asked| match asked {
            Asked::Effect(Effect::Cancel { tag }) => tag.0,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn a_program_gets_no_more_memory_than_its_limit() {
    let mut world = World::new(1);
    let mut job = job(1, &world.blank, turn(&[], &["m"; 6]));
    // What it begins with isn't counted.
    job.limits.memory = 4 << 20;
    assert_eq!(tags(world.run(job)), ["1", "1", "1", "1", "0", "0"]);
}

#[test]
fn every_processor_makes_the_same_nan() {
    let mut world = World::new(1);
    assert_eq!(tags(world.step(1, turn(&[], &["N"]))), ["1"]);
}

#[test]
fn a_program_reads_its_state_through_the_node() {
    let mut world = World::new(1);
    let long = format!(
        r#"{{"status":"failed","reason":"{}","effects":[]}}"#,
        "x".repeat(9_000)
    );
    world.state.insert("long".to_owned(), long);
    let read = ran(world.step(1, turn(&[], &["rlong"])));
    assert_eq!(read.outcome.status, Status::Failed("x".repeat(9_000)));
    let none = ran(world.step(1, turn(&[], &["rnone"])));
    assert_eq!(none.outcome.status, Status::Open);
}

#[test]
fn only_the_new_step_logs_and_only_so_much() {
    let mut world = World::new(1);
    let quiet = r#"{"status":"open","effects":[{"cancel":{"tag":0}}]}"#;
    let done = world.step(1, turn(&[("w old", quiet)], &["w new", "w too"]));
    assert_eq!(done.log, ["w new", "w too"]);

    let line = format!("W{}", "x".repeat(1_000));
    let mut endless = job(1, &world.blank, turn(&[], &[&line]));
    endless.limits.time = Micros(50_000);
    let done = world.run(endless);
    assert!(matches!(done.end, End::Crashed(_)));
    assert_eq!(done.log.len(), 64);
}

#[test]
fn a_start_keeps_what_its_scripts_left() {
    let mut world = World::new(1);
    let script = r#"{"status":"done","effects":[]}"#.to_owned();
    let scripts = vec!["first".to_owned(), script.clone()];
    let End::Loaded(memory) = world.step(1, Task::Load(scripts)).end else {
        panic!("the scripts don't load");
    };
    let program = start(&memory);
    let ran = ran(world.run(job(1, &program, turn(&[], &["s"]))));
    assert_eq!(ran.digest, digest(&[script]));
}

#[test]
fn a_turn_over_the_limit_is_refused_without_a_try() {
    let mut world = World::new(1);
    let event = "x".repeat(1 << 20);
    let events = vec![&event[..]; 64];
    let next = input(&events);
    let task = Task::Run(Turn {
        past: Vec::new(),
        next,
    });
    let done = world.step(1, task);
    assert!(matches!(done.end, End::Crashed(Crash::TooLarge)));
}

#[test]
fn state_over_the_limit_ends_the_step() {
    let mut world = World::new(1);
    let state = "x".repeat((64 << 20) + 1);
    world.state.insert("big".to_owned(), state);
    let done = world.step(1, turn(&[], &["rbig"]));
    assert!(matches!(done.end, End::Crashed(Crash::TooLarge)));
}

#[test]
fn a_step_pays_only_for_itself() {
    let mut world = World::new(1);
    let long = world.step(1, turn(&[], &["b"])).ran;
    let short = world.step(1, turn(&[], &["c"])).ran;
    assert!(short.0 < long.0 / 2, "{short:?} after {long:?}");
}

/// Only the node can write to the file, so this is a disk that fails.
#[test]
fn a_start_that_is_damaged_ends_only_its_own_workers() {
    let cut_short = |file: &File| file.set_len(65536).unwrap();
    let overwritten = |file: &File| file.write_all_at(&[0xff; 4096], 0).unwrap();
    let mut world = World::new(1);
    for (name, damage) in [(1, cut_short as fn(&File)), (2, overwritten)] {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&engine().blank).unwrap();
        let start = Start::new(File::open(file.path()).unwrap(), Digest([name; 32]));
        let step = job(1, &start, turn(&[], &["c"]));
        ran(world.run(step.clone()));
        // Its worker has the file open.
        damage(file.as_file());
        let end = world.run(step).end;
        assert!(matches!(end, End::Crashed(_)), "{name}: {end:?}");
        ran(world.step(1, turn(&[], &["c"])));
    }
}

/// On macOS a locked worker can't even ask for the size of such a file.
#[cfg(target_os = "linux")]
#[test]
fn a_start_that_cannot_be_mapped_ends_its_worker() {
    let mut world = World::new(1);
    let file = tempfile::NamedTempFile::new().unwrap();
    file.as_file().set_len(65536).unwrap();
    let unreadable = File::options().write(true).open(file.path()).unwrap();
    let start = Start::new(unreadable, Digest([1; 32]));
    let end = world.run(job(1, &start, turn(&[], &["c"]))).end;
    assert!(matches!(end, End::Crashed(Crash::Died(_))), "{end:?}");
}
