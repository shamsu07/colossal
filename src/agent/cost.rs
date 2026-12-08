//! Measures what agents cost, for `docs/measurements.md`. It is slow and builds the Go counter, so
//! it runs only when asked:
//!
//! ```text
//! cargo test --release cost -- --ignored --nocapture
//! ```

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use super::*;
use crate::Runtime;

const RUST_COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));
const RUNS: usize = 1_000;

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn cost() {
    for (name, wasm) in [("Rust", RUST_COUNTER.to_vec()), ("Go", go_counter())] {
        measure(name, &wasm);
    }
    idle_agents();
    journal_bytes();
}

fn measure(name: &str, wasm: &[u8]) {
    let started = Instant::now();
    let template = Template::new(wasm).unwrap();
    println!(
        "{name} counter: {} KiB of Wasm, compiled in {:.0?}",
        wasm.len() / 1024,
        started.elapsed()
    );

    let state = State::new();
    let event = tagged(EVENT, b"increment");
    let result = tagged(RESULT, b"1");
    let committed = [Output::Put {
        key: "count".into(),
        value: "1".into(),
    }];
    let (mut instance, mut first, mut warm, mut rebuild) = (vec![], vec![], vec![], vec![]);
    for _ in 0..RUNS {
        let mut live = time(&mut instance, || Live::new(&template, &state).unwrap());
        time(&mut first, || live.run(&event, 0, [0; 32]).unwrap());
        let (_, outputs) = time(&mut warm, || live.run(&result, 0, [0; 32]).unwrap());
        assert_eq!(outputs, committed);

        // After an eviction, a fresh instance replays the first step before the result arrives.
        let mut rebuilt = time(&mut rebuild, || {
            let mut live = Live::new(&template, &state).unwrap();
            live.run(&event, 0, [0; 32]).unwrap();
            live
        });
        let (_, outputs) = rebuilt.run(&result, 0, [0; 32]).unwrap();
        assert_eq!(outputs, committed, "replay brought the count back");
    }
    println!("  fresh instance          {}", summary(instance));
    println!("  first step              {}", summary(first));
    println!("  second step, warm       {}", summary(warm));
    println!("  rebuild after eviction  {}", summary(rebuild));

    let before = rss_kib();
    let mut waiting: Vec<Live> = (0..RUNS)
        .map(|_| {
            let mut live = Live::new(&template, &state).unwrap();
            live.run(&event, 0, [0; 32]).unwrap();
            live
        })
        .collect();
    let resident = (rss_kib() - before) / RUNS as u64;
    let live = &mut waiting[0];
    let memory = live.instance.get_memory(&mut live.store, "memory").unwrap();
    println!(
        "  waiting instance        {} KiB of linear memory, {resident} KiB resident",
        memory.data_size(&live.store) / 1024
    );

    // One increment each for many agents, through the runtime: evicted while they wait, rebuilt
    // when the result arrives, with one journal sync per run.
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = lone_node(&dir.path().join("journal"));
    let agents = 0..RUNS as u64;
    for id in agents.clone() {
        runtime.add(id, &template).unwrap();
    }
    let started = Instant::now();
    for id in agents.clone() {
        runtime.send(id, b"increment").unwrap();
    }
    for call in runtime.run().unwrap() {
        runtime.resume(&call, b"1").unwrap();
    }
    runtime.run().unwrap();
    let elapsed = started.elapsed();
    assert!(
        agents
            .into_iter()
            .all(|id| runtime.state(id).unwrap()["count"] == "1")
    );
    println!(
        "  invocation, end to end  {:.1?} each, with eviction and replay",
        elapsed / RUNS as u32
    );
}

/// The resident memory of an agent that exists but has nothing to run.
fn idle_agents() {
    const AGENTS: u64 = 100_000;
    let dir = tempfile::tempdir().unwrap();
    let template = Template::new(RUST_COUNTER).unwrap();
    let mut runtime = lone_node(&dir.path().join("journal"));
    let before = rss_kib();
    for id in 0..AGENTS {
        runtime.add(id, &template).unwrap();
    }
    println!(
        "idle agent: {} bytes resident each",
        (rss_kib() - before) * 1024 / AGENTS
    );
}

/// The journal bytes of one Rust counter invocation: its event and its two steps.
fn journal_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = lone_node(&path);
    runtime
        .add(1, &Template::new(RUST_COUNTER).unwrap())
        .unwrap();
    let before = fs::metadata(&path).unwrap().len();
    runtime.send(1, b"increment").unwrap();
    for call in runtime.run().unwrap() {
        runtime.resume(&call, b"1").unwrap();
    }
    runtime.run().unwrap();
    println!(
        "journal: {} bytes for one invocation, in two entries",
        fs::metadata(&path).unwrap().len() - before
    );
}

/// Opens a node that forms a group alone, and makes it lead.
fn lone_node(path: &Path) -> Runtime {
    let mut runtime = Runtime::open(path, 1, &[1]).unwrap();
    runtime.campaign().unwrap();
    runtime
}

/// Builds the Go counter, which needs Go 1.24 or later.
fn go_counter() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let wasm = dir.path().join("counter.wasm");
    let status = Command::new("go")
        .args(["build", "-buildmode=c-shared", "-o"])
        .arg(&wasm)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/agents/counter-go"))
        .envs([("GOOS", "wasip1"), ("GOARCH", "wasm")])
        .status()
        .expect("Go is installed");
    assert!(status.success(), "building the Go counter failed");
    fs::read(wasm).unwrap()
}

fn time<T>(samples: &mut Vec<Duration>, run: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let value = run();
    samples.push(started.elapsed());
    value
}

/// The median and the 99th percentile of `samples`.
fn summary(mut samples: Vec<Duration>) -> String {
    samples.sort();
    let median = format!("{:.1?}", samples[samples.len() / 2]);
    let p99 = format!("{:.1?}", samples[samples.len() * 99 / 100]);
    format!("median {median:>9}   p99 {p99:>9}")
}

/// This process's resident memory, in KiB.
fn rss_kib() -> u64 {
    let pid = std::process::id().to_string();
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .unwrap();
    String::from_utf8(output.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}
