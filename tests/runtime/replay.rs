//! Running a partition's history again, offline.

use std::path::Path;

use colossal::{AgentId, Handle, Partition, Template, TenantId, Workers, replay};

use super::{
    COUNTER, Runner, TENANT, WORKER, amount_call, conversation, forward, open, relay, stamp, tally,
    trimmed,
};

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
    assert!(runtime.state(AgentId(4)).unwrap()["rt.failed"].ends_with(" failed"));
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
    assert!(trimmed(&path), "the journal was never trimmed");

    let mut workers = Workers::new(Path::new(WORKER));
    let replay = replay(&path, Partition::ALL, &agents(COUNTER), &mut workers).unwrap();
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

    // A replacement must be reported even if it would produce identical outputs.
    let mut workers = Workers::new(Path::new(WORKER));
    let replay = replay(&path, Partition::ALL, &agents(&tally()), &mut workers).unwrap();
    assert_eq!(replay.steps, steps - 4);
    assert_eq!(replay.diverged.len(), 4);
    assert!(replay.diverged.iter().all(|step| step.agent == AgentId(1)));
    let first = replay.diverged[0].to_string();
    assert!(first.contains("journaled (Waiting, [Call("), "{first}");
}

#[test]
fn a_conversation_sent_whole_each_time_survives_restarts_and_replays() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let agents: &[&[u8]] = &[&conversation()];
    let id = AgentId(1);
    let mut said = b"question".to_vec();
    let mut runtime = open(&path, agents);
    runtime.send(id, &said).unwrap();
    for turn in 0..11 {
        let call = runtime.run().unwrap().remove(0);
        assert_eq!(call.request, said);
        // The next leader builds the same request again from what the log holds.
        drop(runtime);
        runtime = open(&path, agents);
        assert_eq!(runtime.run().unwrap(), std::slice::from_ref(&call));
        let answer = vec![turn; 16 << 10];
        runtime.resume(&call, &answer).unwrap();
        said.extend(answer);
    }
    assert!(runtime.run().unwrap().is_empty());
    assert_eq!(runtime.state(id).unwrap()["said"].len(), said.len());
    drop(runtime);
    assert!(trimmed(&path), "the journal was never trimmed");

    let mut workers = Workers::new(Path::new(WORKER));
    let agent = (id, TENANT, Template::new(&conversation()));
    let replay = replay(&path, Partition::ALL, &[agent], &mut workers).unwrap();
    assert!(replay.diverged.is_empty(), "{}", replay.diverged[0]);
    assert_eq!((replay.steps, replay.gap), (12, None));
}
