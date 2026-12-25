//! Agents that do harm, next to good ones.

use std::env;
use std::time::{Duration, Instant};

use colossal_core::Micros;
use colossal_worker::{Crash, Done, End, Job, Task};

use crate::world::{FIRST, World, job, turn};

type IsExpected = fn(&Crash) -> bool;

/// What each does wrong, and what becomes of its worker.
fn harm() -> [(&'static str, IsExpected); 8] {
    [
        ("l", |crash| matches!(crash, Crash::OverTime)),
        ("a", |crash| matches!(crash, Crash::Broke(_))),
        (
            "d",
            |crash| matches!(crash, Crash::Broke(why) if why.contains("stack")),
        ),
        ("g", |crash| matches!(crash, Crash::Garbage(_))),
        ("G", |crash| matches!(crash, Crash::Broke(_))),
        ("o", |crash| matches!(crash, Crash::Broke(_))),
        (
            "f",
            |crash| matches!(crash, Crash::Broke(why) if why == "the engine gave up"),
        ),
        ("t", |crash| matches!(crash, Crash::Broke(_))),
    ]
}

fn is_first(done: &Done) -> bool {
    matches!(&done.end, End::Ran(ran) if ran.digest == colossal_worker::digest(&[FIRST.to_owned()]))
}

#[test]
fn each_way_to_do_harm_ends_two_workers_and_says_why() {
    let mut world = World::new(4);
    for (event, is_expected) in harm() {
        let done = world.step(1, turn(&[], &[event]));
        match done.end {
            End::Crashed(crash) => assert!(is_expected(&crash), "{event}: {crash:?}"),
            other => panic!("{event}: {other:?}"),
        }
        assert!(is_first(&world.step(1, turn(&[], &["c"]))), "{event}");
    }
}

/// `COLOSSAL_ROUNDS=1000` runs as many as the design asks for.
#[test]
fn bad_agents_stop_only_themselves() {
    let rounds = env::var("COLOSSAL_ROUNDS").map_or(5, |rounds| rounds.parse().unwrap());
    let mut world = World::new(4);
    let blank = world.blank.clone();
    for round in 0..rounds {
        let mut jobs = Vec::new();
        for (boundary, (event, _)) in (1..).zip(harm()) {
            let mut bad = job(boundary, &blank, turn(&[], &[event]));
            bad.limits.time = Micros(150_000);
            // Some do it in a boundary of their own, and some next to others.
            jobs.extend([bad, job(boundary, &blank, turn(&[], &["c"]))]);
            jobs.push(job(100 + boundary, &blank, turn(&[], &["c"])));
        }
        for (index, done) in world.run_all(jobs).iter().enumerate() {
            if index % 3 == 0 {
                assert!(
                    matches!(done.end, End::Crashed(_)),
                    "{round}, {index}: {done:?}"
                );
            } else {
                assert!(is_first(done), "{round}, {index}: {done:?}");
            }
        }
        assert!(!world.pool.is_sick());
    }
}

#[test]
fn a_long_step_holds_up_no_short_one() {
    let mut world = World::new(1);
    let blank = world.blank.clone();
    let long = |boundary| job(boundary, &blank, turn(&[], &["l"]));
    let started = Instant::now();
    let long: Vec<Job> = vec![long(1), long(1), long(2)];
    let tickets: Vec<_> = long.into_iter().map(|job| world.pool.start(job)).collect();
    assert!(is_first(&world.step(3, turn(&[], &["c"]))));
    assert!(started.elapsed() < Duration::from_secs(1));
    // One processor, so one boundary may have one out, whatever the others have.
    let mut left = tickets.len();
    while left > 0 {
        left -= world.wait().len();
    }
}

#[test]
fn a_script_that_throws_makes_no_start() {
    let mut world = World::new(1);
    let scripts = vec!["fine".to_owned(), "!not fine".to_owned()];
    match world.step(1, Task::Load(scripts)).end {
        End::Crashed(Crash::Broke(why)) => assert_eq!(why, "!not fine"),
        other => panic!("{other:?}"),
    }
}
