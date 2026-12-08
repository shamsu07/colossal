//! Runs the `greeter` agent through one invocation, with a crash while it waits for an external
//! call.

use std::{env, fs, io};

use colossal::{Agent, State};
use wasmtime::{Engine, Result};

const GREETER: &[u8] = include_bytes!(env!("GREETER_WASM"));

fn main() -> Result<()> {
    let engine = Engine::default();
    let path = env::temp_dir().join("colossal-demo.journal");
    if let Err(err) = fs::remove_file(&path)
        && err.kind() != io::ErrorKind::NotFound
    {
        return Err(err.into());
    }
    let open = || {
        let genesis = State::from([("greeting".into(), "Hello".into())]);
        Agent::open(&engine, GREETER, &path, genesis)
    };

    let mut agent = open()?;
    println!("state:    {:?}", agent.state());
    let (status, _) = agent.start(b"greet")?;
    println!("step 1:   read the greeting, asked for an external call -> {status:?}");

    drop(agent);
    println!("crash:    the process is gone; the journal file remains");

    let mut agent = open()?;
    let request = agent.pending_call().expect("the agent waits for a call");
    let result = external_call(request);
    println!(
        "restart:  read the journal, re-issued the pending call {:?}",
        String::from_utf8_lossy(request)
    );

    let (status, _) = agent.resume(&result)?;
    let result_text = String::from_utf8_lossy(&result);
    println!("step 2:   rebuilt by replay, got {result_text:?} -> {status:?}");
    println!("state:    {:?}", agent.state());
    Ok(())
}

/// Stands in for the outside world: answers the agent's request for a name.
fn external_call(request: &[u8]) -> Vec<u8> {
    match request {
        b"name" => b"world".to_vec(),
        other => panic!("unexpected request: {:?}", String::from_utf8_lossy(other)),
    }
}
