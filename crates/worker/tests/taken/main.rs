//! The pool against workers that somebody has taken over. This program plays them: started with a
//! number, as a pool starts a worker with its program's memory, it speaks the frames by itself and
//! plays the trick with that number. Otherwise it runs the tests.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;
use std::{env, io, process, thread};

use colossal_worker::{Crash, Done, End, Job};
use world::{World, job, ran, start, tag, turn};

#[path = "../pool/world.rs"]
#[expect(dead_code, reason = "the tests of the pool use the rest")]
mod world;

const READY: u8 = 0;
const READ: u8 = 1;
const LOG: u8 = 2;
const RAN: u8 = 3;
const LOADED: u8 = 5;

/// Ends before it is ready.
const NEVER_READY: u64 = 1;
/// Answers each step with the number of steps that it has seen.
const COUNT: u64 = 2;
/// Answers the second step with how long it could do as it liked since the first.
const BUSY_WHILE_IDLE: u64 = 3;
const ANSWER_TWICE: u64 = 4;
const LOG_WITHOUT_END: u64 = 5;
const HUGE_FRAME: u64 = 6;
const ASK_TWICE: u64 = 7;
const WRONG_KIND: u64 = 8;
const HANG_UP: u64 = 9;
const ANSWER_BEFORE_THE_TASK: u64 = 10;
/// Answers a step with the beginning of a start.
const START: u64 = 11;

fn main() {
    if let Some(trick) = env::args().nth(1).and_then(|trick| trick.parse().ok()) {
        play(trick);
        return;
    }
    let tests: [(&str, fn()); 6] = [
        (
            "a_worker_never_works_for_another",
            a_worker_never_works_for_another,
        ),
        ("an_idle_worker_gets_no_time", an_idle_worker_gets_no_time),
        (
            "an_old_answer_is_not_the_next_one",
            an_old_answer_is_not_the_next_one,
        ),
        (
            "a_reply_out_of_turn_ends_the_worker",
            a_reply_out_of_turn_ends_the_worker,
        ),
        (
            "a_worker_that_hangs_up_is_dead",
            a_worker_that_hangs_up_is_dead,
        ),
        (
            "no_task_is_blamed_for_a_failed_start",
            no_task_is_blamed_for_a_failed_start,
        ),
    ];
    for (name, test) in tests {
        if cfg!(target_os = "macos") && name == "an_idle_worker_gets_no_time" {
            println!("test {name} ... ignored, only Linux stops them");
            continue;
        }
        test();
        println!("test {name} ... ok");
    }
}

fn frame(kind: u8, body: &[u8]) -> Vec<u8> {
    let len = u32::try_from(body.len()).unwrap().to_le_bytes();
    [&len[..], &[kind], body].concat()
}

fn answer(tag: usize) -> Vec<u8> {
    let outcome = format!(r#"{{"status":"open","effects":[{{"cancel":{{"ask":{tag}}}}}]}}"#);
    let len = u32::try_from(outcome.len()).unwrap().to_le_bytes();
    frame(
        RAN,
        &[&1_u32.to_le_bytes()[..], &len, outcome.as_bytes()].concat(),
    )
}

/// Reads a request, or ends with the connection.
fn hear(node: &mut UnixStream) {
    let mut head = [0; 5];
    if node.read_exact(&mut head).is_err() {
        process::exit(0);
    }
    let len = u32::from_le_bytes(*head.first_chunk().unwrap());
    let mut body = vec![0; usize::try_from(len).unwrap()];
    node.read_exact(&mut body).unwrap();
}

fn play(trick: u64) {
    if trick == NEVER_READY {
        process::exit(1);
    }
    let mut node = UnixStream::from(io::stdin().as_fd().try_clone_to_owned().unwrap());
    if trick == ANSWER_BEFORE_THE_TASK {
        node.write_all(&answer(1)).unwrap();
    }
    node.write_all(&frame(READY, &[])).unwrap();
    for count in 1.. {
        hear(&mut node);
        let said = match trick {
            BUSY_WHILE_IDLE => {
                node.write_all(&answer(0)).unwrap();
                let mut naps = 0;
                while !has_request(&node) {
                    thread::sleep(Duration::from_millis(1));
                    naps += 1;
                }
                hear(&mut node);
                answer(naps)
            }
            ANSWER_TWICE => [answer(1), answer(666)].concat(),
            LOG_WITHOUT_END => loop {
                if node.write_all(&frame(LOG, b"line")).is_err() {
                    process::exit(0);
                }
            },
            HUGE_FRAME => [&u32::MAX.to_le_bytes()[..], &[RAN]].concat(),
            ASK_TWICE => [frame(READ, b"a"), frame(READ, b"b")].concat(),
            WRONG_KIND => frame(200, &[]),
            START => [&(1_u32 << 20).to_le_bytes()[..], &[LOADED]].concat(),
            HANG_UP => {
                node.shutdown(std::net::Shutdown::Both).unwrap();
                thread::sleep(Duration::from_secs(60));
                Vec::new()
            }
            _ => answer(count),
        };
        // The node may have ended this process's connection already.
        if node.write_all(&said).is_err() {
            process::exit(0);
        }
    }
}

/// Whether there is something to read, without reading it.
fn has_request(node: &UnixStream) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    let mut node = [PollFd::new(node, PollFlags::IN)];
    poll(&mut node, Some(&Timespec::default())).unwrap() > 0
}

fn taken() -> World {
    World::with(&env::current_exe().unwrap(), 2, "c")
}

fn play_with(world: &World, boundary: u64, trick: u64) -> Job {
    let mut job = job(boundary, &world.blank, turn(&[], &["c"]));
    job.limits.memory = trick;
    job
}

/// The number that a worker answered with.
fn number(done: Done) -> u64 {
    match &ran(done).outcome.asked[..] {
        [asked] => tag(asked),
        other => panic!("{other:?}"),
    }
}

fn a_worker_never_works_for_another() {
    let mut world = taken();
    let mut count = |boundary| {
        let job = play_with(&world, boundary, COUNT);
        number(world.run(job))
    };
    assert_eq!(
        [count(1), count(1), count(2), count(1), count(2)],
        [1, 2, 1, 3, 2]
    );

    let mut other_start = play_with(&world, 1, COUNT);
    other_start.start = start(b"another program");
    assert_eq!(number(world.run(other_start)), 1);
}

fn an_idle_worker_gets_no_time() {
    let mut world = taken();
    world.run(play_with(&world, 1, BUSY_WHILE_IDLE));
    thread::sleep(Duration::from_millis(300));
    let naps = number(world.run(play_with(&world, 1, BUSY_WHILE_IDLE)));
    assert!(naps < 50, "it took {naps} naps while it was idle");
}

fn an_old_answer_is_not_the_next_one() {
    let mut world = taken();
    for _ in 0..3 {
        assert_eq!(number(world.run(play_with(&world, 1, ANSWER_TWICE))), 1);
    }
}

fn a_reply_out_of_turn_ends_the_worker() {
    let mut world = taken();
    for trick in [LOG_WITHOUT_END, HUGE_FRAME, ASK_TWICE, WRONG_KIND, START] {
        let done = world.run(play_with(&world, 1, trick));
        assert!(
            matches!(done.end, End::Crashed(Crash::Garbage(_))),
            "{trick}: {done:?}"
        );
        assert!(done.log.len() <= 64 << 10, "{trick}");
    }
    // Before it has a task there is none to blame.
    let done = world.run(play_with(&world, 1, ANSWER_BEFORE_THE_TASK));
    assert!(matches!(done.end, End::NotRun), "{done:?}");
}

fn a_worker_that_hangs_up_is_dead() {
    let mut world = taken();
    let done = world.run(play_with(&world, 1, HANG_UP));
    assert!(matches!(done.end, End::Crashed(Crash::Died(_))), "{done:?}");
}

fn no_task_is_blamed_for_a_failed_start() {
    let mut world = taken();
    let done = world.run(play_with(&world, 1, NEVER_READY));
    assert!(matches!(done.end, End::NotRun), "{done:?}");

    let mut world = World::with(Path::new("/no/such/program"), 1, "c");
    let done = world.step(1, turn(&[], &["c"]));
    assert!(matches!(done.end, End::NotRun), "{done:?}");
}
