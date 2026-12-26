//! What the pool does as time passes. The workers here are programs of the system that never say
//! anything, and the time is made up.

use colossal_core::{Seed, Time};
use sha2::Sha256;

use super::worker::{IDLE, LIFE, SILENCE};
use super::*;
use crate::outcome::{Outcome, Status};
use crate::turn::Input;

const NO_STATE: fn(Ticket, &str) -> Option<String> = |_, _| None;
const SECOND: Duration = Duration::from_secs(1);

pub(super) fn job(boundary: u64) -> Job {
    let next = Input {
        time: Time(0),
        seed: Seed([0; 32]),
        events: vec![String::new()],
    };
    Job {
        boundary: BoundaryId(boundary),
        start: Start::new(tempfile::tempfile().unwrap(), Digest([0; 32])),
        // `sleep` takes it for the seconds that it has to sleep.
        limits: Limits {
            memory: 60,
            time: Micros(150_000),
        },
        task: Task::Run(Turn {
            past: Vec::new(),
            next,
        }),
    }
}

/// A pool whose first probe is due at `now`.
fn pool(program: &str, now: Instant) -> Pool {
    let engine = tempfile::NamedTempFile::new().unwrap();
    let hash = Sha256::digest(b"").into();
    let mut pool = Pool::new(Setup {
        program: program.into(),
        code: Code::open(engine.path(), hash).unwrap(),
        processors: 2,
        workers: 4,
        probe: Probe {
            job: job(0),
            digest: Digest([1; 32]),
        },
    });
    pool.next_probe = now;
    pool
}

fn probe_ends(pool: &mut Pool, digest: Digest) {
    let work = Work::new(Purpose::Probe, job(0), Instant::now());
    let outcome = Outcome {
        status: Status::Open,
        asked: Vec::new(),
    };
    let end = End::Ran(Ran {
        events: 1,
        digest,
        outcome,
    });
    let finish = Finish::Answered {
        end,
        ran: Micros(1),
        log: Vec::new(),
    };
    pool.settle(work, finish, Instant::now());
}

#[test]
fn two_failed_probes_in_a_row_say_that_the_machine_is_sick() {
    let now = Instant::now();
    let mut pool = pool("/bin/sleep", now);
    pool.pump_at(now, NO_STATE);
    assert_eq!(pool.busy().count(), 1);
    pool.pump_at(now + SILENCE, NO_STATE);
    assert!(!pool.is_sick());
    // The next one is due by now, since the first took so long.
    pool.pump_at(now + 2 * SILENCE, NO_STATE);
    assert!(pool.is_sick());

    probe_ends(&mut pool, Digest([1; 32]));
    assert!(!pool.is_sick());
    // A wrong answer is as bad as none.
    probe_ends(&mut pool, Digest([2; 32]));
    probe_ends(&mut pool, Digest([2; 32]));
    assert!(pool.is_sick());
}

#[test]
fn a_probe_runs_every_ten_seconds_and_in_a_new_worker() {
    let now = Instant::now();
    let mut pool = pool("/bin/sleep", now);
    let program = pool.setup.program.clone();
    let resting = Worker::resting(&program, &pool.setup.code, &pool.setup.probe.job, now);
    pool.workers.push(resting);
    pool.pump_at(now, NO_STATE);
    assert_eq!(pool.workers.len(), 2);
    assert_eq!(pool.next_probe, now + PROBE_EVERY);
    pool.pump_at(now + SECOND, NO_STATE);
    assert_eq!(pool.busy().count(), 1);
}

#[test]
fn a_second_try_gets_a_new_worker() {
    let now = Instant::now();
    let mut pool = pool("/bin/sleep", now + LIFE);
    let program = pool.setup.program.clone();
    let job = job(1);
    let resting = Worker::resting(&program, &pool.setup.code, &job, now);
    pool.workers.push(resting);
    pool.launch(Purpose::Again(Ticket(1)), job.clone(), now);
    assert_eq!(pool.workers.len(), 2);
    pool.launch(Purpose::First(Ticket(2)), job, now);
    assert_eq!(pool.workers.len(), 2);
}

#[test]
fn a_worker_that_never_gets_ready_is_given_up() {
    let now = Instant::now();
    let mut pool = pool("/bin/sleep", now + LIFE);
    pool.start_at(now, job(1));
    assert_eq!(pool.due(), now + SILENCE);
    assert!(pool.pump_at(now, NO_STATE).is_empty());
    assert!(pool.pump_at(now + SILENCE, NO_STATE).is_empty());
    let done = pool.pump_at(now + 2 * SILENCE, NO_STATE);
    assert!(matches!(
        done[..],
        [Done {
            end: End::NotRun,
            ..
        }]
    ));
}

#[test]
fn a_worker_is_kept_for_a_while_and_no_longer() {
    let now = Instant::now();
    let mut pool = pool("/bin/sleep", now + 2 * LIFE);
    let program = pool.setup.program.clone();
    let worker = Worker::resting(&program, &pool.setup.code, &job(1), now);
    pool.workers.push(worker);
    assert_eq!(pool.due(), now + IDLE);
    pool.pump_at(now + SECOND, NO_STATE);
    assert_eq!(pool.workers.len(), 1);
    pool.pump_at(now + IDLE, NO_STATE);
    assert_eq!(pool.workers.len(), 0);
}

#[test]
fn the_worker_that_was_idle_for_longest_makes_room() {
    let now = Instant::now();
    let mut pool = pool("/bin/sleep", now + LIFE);
    let program = pool.setup.program.clone();
    for (boundary, seconds) in [(1, 3), (2, 1), (3, 2), (4, 4)] {
        let since = now + seconds * SECOND;
        let worker = Worker::resting(&program, &pool.setup.code, &job(boundary), since);
        pool.workers.push(worker);
    }
    pool.start_at(now, job(5));
    let left = pool.workers.iter().filter_map(Worker::idle_since);
    let mut left: Vec<_> = left.collect();
    left.sort();
    assert_eq!(left, [2, 3, 4].map(|seconds| now + seconds * SECOND));
    assert_eq!(pool.busy().count(), 1);
}

#[test]
fn a_task_that_takes_long_gives_way_but_not_without_end() {
    let now = Instant::now();
    let mut pool = pool("/bin/sleep", now + LIFE);
    for boundary in 1..=12 {
        pool.start_at(now, job(boundary));
    }
    assert_eq!(pool.busy().count(), 2);
    let mut later = now;
    for busy in [4, 6, 8, 8] {
        later += GIVES_WAY;
        pool.pump_at(later, NO_STATE);
        assert_eq!(pool.busy().count(), busy);
    }
}

#[test]
fn a_boundary_gets_no_more_than_the_processors() {
    let now = Instant::now();
    let mut pool = pool("/bin/sleep", now + LIFE);
    for _ in 0..6 {
        pool.start_at(now, job(1));
    }
    pool.pump_at(now + GIVES_WAY, NO_STATE);
    assert_eq!(pool.busy().count(), 2);
}
