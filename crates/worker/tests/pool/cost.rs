//! What workers cost, for `docs/measurements.md`:
//!
//! ```sh
//! cargo build --release -p colossal-worker
//! COLOSSAL_WORKERS=2000 cargo test --release -p colossal-worker --test pool cost \
//!     -- --ignored --nocapture --test-threads 1
//! ```

use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, fs};

use colossal_worker::Start;

use crate::javascript::{JavaScript, built, message};
use crate::world::{World, job, ran, turn};

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

/// From the job to its answer, in a new worker each time and in one that stays.
fn measure(name: &str, world: &mut World, start: &Start, event: &str) {
    let mut boundary = 1_000;
    let mut time = |is_new: bool, count| {
        let times = (0..count).map(|_| {
            boundary += u64::from(is_new);
            let mut job = job(boundary, start, turn(&[], &[event]));
            job.limits.memory = 256 << 20;
            let began = Instant::now();
            let done = world.run(job);
            let took = began.elapsed();
            ran(done);
            took
        });
        median(times.collect())
    };
    let new = time(true, 50);
    let kept = time(false, 500);
    println!("{name}: {new:.2?} in a new worker, {kept:.2?} in one that stays");
}

#[test]
#[ignore = "a measurement"]
fn a_start_and_a_step() {
    let mut world = World::new(2);
    let blank = world.blank.clone();
    measure("the engine of the tests", &mut world, &blank, "c");
}

#[test]
#[ignore = "a measurement, and needs the engine to be built"]
fn a_start_and_a_step_in_javascript() {
    let mut js = JavaScript::new(2);
    let mut measure = |name: &str, text| {
        let began = Instant::now();
        let start = js.load(text);
        println!("{name}: {:.0?} to load", began.elapsed());
        measure(name, &mut js.world, &start, &message("hi"));
    };
    let one_line = "process.getBuiltinModule('colossal').agent(() => 1)";
    measure("one line", one_line.to_owned());
    for name in [
        "budget",
        "ai-sdk",
        "anthropic",
        "langgraph",
        "openai",
        "deep-research",
    ] {
        measure(
            name,
            String::from_utf8(built(&format!("{name}.js"))).unwrap(),
        );
    }
}

#[test]
#[ignore = "a measurement"]
fn the_memory_of_many_workers() {
    let count = env::var("COLOSSAL_WORKERS").map_or(100, |count| count.parse().unwrap());
    let mut world = World::new(2);
    let blank = world.blank.clone();
    let before = memory();
    for boundary in 1..=count {
        ran(world.run(job(boundary, &blank, turn(&[], &["c"]))));
    }
    let used = memory().saturating_sub(before);
    println!("{count} idle workers: {} KiB each", used / count);
}

/// The memory in use, in KiB: on Linux of the whole machine, so that pages that workers share count
/// once, and elsewhere the sum of what each of them has.
fn memory() -> u64 {
    if let Ok(memory) = fs::read_to_string("/proc/meminfo") {
        let field = |name| {
            let line = memory.lines().find(|line| line.starts_with(name)).unwrap();
            line.split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u64>()
                .unwrap()
        };
        return field("MemTotal:") - field("MemAvailable:");
    }
    let list = Command::new("ps")
        .args(["-axo", "rss=,comm="])
        .output()
        .unwrap();
    let list = String::from_utf8(list.stdout).unwrap();
    let workers = list.lines().filter(|line| line.ends_with("/worker"));
    let sizes = workers.map(|line| {
        line.split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    });
    sizes.sum()
}
