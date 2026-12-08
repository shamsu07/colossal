//! Runs ten thousand counter agents through two increments each, with a crash while they wait on
//! their external calls.

use std::time::Instant;
use std::{env, fs, io};

use colossal::{Runtime, Template};
use wasmtime::Result;

const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));
const AGENTS: u64 = 10_000;

fn main() -> Result<()> {
    let dir = env::temp_dir().join("colossal-demo");
    if let Err(err) = fs::remove_dir_all(&dir)
        && err.kind() != io::ErrorKind::NotFound
    {
        return Err(err.into());
    }
    fs::create_dir(&dir)?;
    let template = Template::new(COUNTER)?;
    // One node, which leads alone.
    let open = || -> Result<Runtime> {
        let mut runtime = Runtime::open(&dir.join("journal"), 1, &[1])?;
        runtime.campaign()?;
        for id in 0..AGENTS {
            runtime.add(id, &template)?;
        }
        Ok(runtime)
    };
    let started = Instant::now();

    let mut runtime = open()?;
    for id in 0..AGENTS {
        runtime.send(id, b"increment")?;
        runtime.send(id, b"increment")?;
    }
    let calls = runtime.run()?;
    println!("sent:     two increments to each of {AGENTS} agents");
    println!(
        "run:      {} agents read their count and wait on a call; the second increments queue",
        calls.len()
    );

    drop(runtime);
    let mut runtime = open()?;
    let mut calls = runtime.run()?;
    println!(
        "crash:    restarted from the journal, which released {} calls again",
        calls.len()
    );

    while !calls.is_empty() {
        let answered = calls.len();
        for call in calls {
            runtime.resume(&call, &external_call(&call.request))?;
        }
        calls = runtime.run()?;
        println!(
            "answer:   {answered} calls answered, {} new calls made",
            calls.len()
        );
    }

    let counted_two = (0..AGENTS)
        .filter(|&id| runtime.state(id).and_then(|state| state.get("count")) == Some(&"2".into()))
        .count();
    println!(
        "done:     {counted_two} of {AGENTS} agents counted to 2 in {:.2?}",
        started.elapsed()
    );
    Ok(())
}

/// Stands in for the outside world: every counter is told to add 1.
fn external_call(request: &[u8]) -> Vec<u8> {
    match request {
        b"amount" => b"1".to_vec(),
        other => panic!("unexpected request: {:?}", String::from_utf8_lossy(other)),
    }
}
