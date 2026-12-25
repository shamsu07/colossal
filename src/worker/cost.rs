//! The numbers in `docs/measurements.md`. Slow, and needs Go, so it runs only when asked:
//!
//! ```text
//! cargo test --release cost -- --ignored --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, fs};

use super::*;
use crate::agent::{AgentId, Output, State};
use crate::testing::COUNTER;
use crate::{Partition, Runtime, TenantId};

const RUNS: usize = 1_000;

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn cost() {
    for (name, wasm) in [("Rust", COUNTER.to_vec()), ("Go", go_counter())] {
        measure(name, &wasm);
    }
    idle_agents();
    journal_bytes();
}

#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn measure(name: &str, wasm: &[u8]) {
    let started = Instant::now();
    let compiled = Compiled::new(wasm, 1 + u32::try_from(RUNS).unwrap()).unwrap();
    println!(
        "{name} counter: {} KiB of Wasm, compiled in {:.0?}",
        wasm.len() / 1024,
        started.elapsed()
    );

    let state = State::new();
    let event = Input::Event(b"increment");
    let result = Input::Result(b"1");
    let committed = [Output::Put {
        key: "count".into(),
        value: "1".into(),
    }];
    let (mut instance, mut first, mut warm, mut rebuild) = (vec![], vec![], vec![], vec![]);
    for _ in 0..RUNS {
        let mut live = time(&mut instance, || Live::new(&compiled, &state).unwrap());
        time(&mut first, || live.run(event, 0, [0; 32]).unwrap());
        let (_, outputs) = time(&mut warm, || live.run(result, 0, [0; 32]).unwrap());
        assert_eq!(outputs, committed);

        let mut rebuilt = time(&mut rebuild, || {
            let mut live = Live::new(&compiled, &state).unwrap();
            live.run(event, 0, [0; 32]).unwrap();
            live
        });
        let (_, outputs) = rebuilt.run(result, 0, [0; 32]).unwrap();
        assert_eq!(outputs, committed, "replay brought the count back");
    }
    println!("  fresh instance          {}", summary(instance));
    println!("  first step              {}", summary(first));
    println!("  second step, warm       {}", summary(warm));
    println!("  rebuild by replay       {}", summary(rebuild));

    let before = rss_kib();
    let mut waiting: Vec<Live> = (0..RUNS)
        .map(|_| {
            let mut live = Live::new(&compiled, &state).unwrap();
            live.run(event, 0, [0; 32]).unwrap();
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

    // Through the runtime: a round trip to the worker per step, replay, and one journal sync per
    // run. Agent 0 starts the worker and has it compile the template, which is not timed.
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = lone_node(&dir.path().join("journal"));
    let template = Template::new(wasm);
    for id in (0..=RUNS as u64).map(AgentId) {
        runtime.add(id, TenantId(1), &template).unwrap();
    }
    let mut workers = Workers::new(&worker());
    increment(&mut runtime, &mut workers, [AgentId(0)]);
    let agents = (1..=RUNS as u64).map(AgentId);
    let started = Instant::now();
    increment(&mut runtime, &mut workers, agents.clone());
    let elapsed = started.elapsed();
    assert!(
        agents
            .into_iter()
            .all(|id| runtime.state(id).unwrap()["count"] == "1")
    );
    println!(
        "  invocation, end to end  {:.1?} each, in a worker",
        elapsed / u32::try_from(RUNS).unwrap()
    );
}

fn increment(
    runtime: &mut Runtime,
    workers: &mut Workers,
    agents: impl IntoIterator<Item = AgentId>,
) {
    for id in agents {
        runtime.send(id, b"increment").unwrap();
    }
    for call in runtime.run(workers).unwrap() {
        runtime.resume(&call, b"1").unwrap();
    }
    runtime.run(workers).unwrap();
}

fn idle_agents() {
    const AGENTS: u64 = 100_000;
    let dir = tempfile::tempdir().unwrap();
    let template = Template::new(COUNTER);
    let mut runtime = lone_node(&dir.path().join("journal"));
    let before = rss_kib();
    for id in (0..AGENTS).map(AgentId) {
        runtime.add(id, TenantId(1), &template).unwrap();
    }
    println!(
        "idle agent: {} bytes resident each",
        (rss_kib() - before) * 1024 / AGENTS
    );
}

fn journal_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = lone_node(&path);
    let agents = (0..RUNS as u64).map(AgentId);
    for id in agents.clone() {
        runtime
            .add(id, TenantId(1), &Template::new(COUNTER))
            .unwrap();
    }
    // Zeros follow what has been written.
    let written = || {
        let file = fs::read(&path).unwrap();
        file.iter().rposition(|byte| *byte != 0).unwrap()
    };
    let before = written();
    increment(&mut runtime, &mut Workers::new(&worker()), agents);
    println!(
        "journal: {} bytes for one invocation, in two entries shared by {RUNS}",
        (written() - before) / RUNS
    );
}

/// A one-node group, already leading.
fn lone_node(path: &Path) -> Runtime {
    let mut runtime = Runtime::open(path, Partition::ALL, 1, &[1]).unwrap();
    runtime.campaign().unwrap();
    runtime
}

/// `cargo test` builds the worker in the directory above the one that holds this test.
fn worker() -> PathBuf {
    let tests = env::current_exe().unwrap();
    let worker = tests.parent().unwrap().with_file_name("colossal-worker");
    assert!(
        worker.exists(),
        "run the whole `cargo test`, which builds the worker"
    );
    worker
}

/// Needs Go 1.24 or later.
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

fn summary(mut samples: Vec<Duration>) -> String {
    samples.sort();
    let median = format!("{:.1?}", samples[samples.len() / 2]);
    let p99 = format!("{:.1?}", samples[samples.len() * 99 / 100]);
    format!("median {median:>9}   p99 {p99:>9}")
}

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
