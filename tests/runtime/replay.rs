//! Running a partition's history again, offline.

use std::fs;
use std::path::Path;

use colossal::{AgentId, Handle, Template, TenantId, Workers, replay};

use super::{COUNTER, Runner, TENANT, WORKER, amount_call, forward, open, relay, stamp, tally};

/// The counter, the tally, the stamp and the relay, as agents 1 to 4, with `counter` as agent 1's
/// code.
fn agents(counter: &[u8]) -> [(AgentId, TenantId, Template); 4] {
    [
        (AgentId(1), TENANT, Template::new(counter)),
        (AgentId(2), TENANT, Template::new(&tally())),
        (AgentId(3), TENANT, Template::new(&stamp())),
        (AgentId(4), TENANT, Template::new(&relay())),
    ]
}

fn open_all(path: &Path) -> Runner {
    open(path, &[COUNTER, &tally(), &stamp(), &relay()])
}

/// Runs the agents through `rounds` events each, the relay's sending through a handle it doesn't
/// hold, which fails its step. Returns how many steps they journaled.
fn run(runtime: &mut Runner, rounds: u64) -> u64 {
    let event = vec![b'x'; 8 << 10];
    for _ in 0..rounds {
        runtime.send(AgentId(1), &event).unwrap();
        runtime.send(AgentId(2), b"tally").unwrap();
        runtime.send(AgentId(3), b"stamp").unwrap();
        runtime
            .send(AgentId(4), &forward(Handle(7), b"hi"))
            .unwrap();
        for call in runtime.run().unwrap() {
            runtime.resume(&call, b"1").unwrap();
        }
        assert!(runtime.run().unwrap().is_empty());
    }
    assert!(runtime.state(AgentId(4)).unwrap().is_empty());
    rounds * 6
}

#[test]
fn every_journaled_step_runs_again_to_the_same_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open_all(&path);
    let steps = run(&mut runtime, 32);
    // An invocation left open replays too.
    runtime.send(AgentId(1), b"increment").unwrap();
    amount_call(&mut runtime, AgentId(1));
    drop(runtime);
    let bytes = fs::metadata(&path).unwrap().len();
    assert!(
        bytes < 128 << 10,
        "{bytes} bytes: the journal was never trimmed"
    );

    let mut workers = Workers::new(Path::new(WORKER));
    let replay = replay(&path, &agents(COUNTER), &mut workers).unwrap();
    let diverged: Vec<String> = replay.diverged.iter().map(ToString::to_string).collect();
    assert!(diverged.is_empty(), "{diverged:#?}");
    assert_eq!((replay.steps, replay.gap), (steps + 1, None));
}

#[test]
fn a_step_that_runs_to_another_outcome_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open_all(&path);
    let steps = run(&mut runtime, 2);
    drop(runtime);

    // Agent 1's code changed: each of its steps runs to another outcome, and only its.
    let mut workers = Workers::new(Path::new(WORKER));
    let replay = replay(&path, &agents(&tally()), &mut workers).unwrap();
    assert_eq!(replay.steps, steps);
    assert_eq!(replay.diverged.len(), 4);
    assert!(replay.diverged.iter().all(|step| step.agent == AgentId(1)));
    let first = replay.diverged[0].to_string();
    assert!(first.contains("journaled (Waiting, [Call("), "{first}");
}
