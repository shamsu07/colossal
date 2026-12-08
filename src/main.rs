//! Runs the `greeter` agent through one invocation, evicting it while it waits for an external call.

use colossal::{Agent, Output, State};
use wasmtime::{Engine, Result};

const GREETER: &[u8] = include_bytes!(env!("GREETER_WASM"));

fn main() -> Result<()> {
    let state = State::from([("greeting".into(), "Hello".into())]);
    let mut agent = Agent::new(&Engine::default(), GREETER, state)?;
    println!("state:   {:?}", agent.state());

    let (status, outputs) = agent.start(b"greet")?;
    println!("step 1:  read the greeting, asked for an external call -> {status:?}");

    agent.evict();
    println!("evicted: the live instance is gone; the journal remains");

    let result = external_call(&outputs);
    let (status, _) = agent.resume(&result)?;
    let result_text = String::from_utf8_lossy(&result);
    println!("step 2:  rebuilt by replay, got {result_text:?} -> {status:?}");
    println!("state:   {:?}", agent.state());
    Ok(())
}

/// Stands in for the outside world: answers the agent's request for a name.
fn external_call(outputs: &[Output]) -> Vec<u8> {
    match outputs {
        [Output::Call(request)] if request == b"name" => b"world".to_vec(),
        other => panic!("unexpected request: {other:?}"),
    }
}
