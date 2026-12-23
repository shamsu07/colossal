//! Agents' invocations on a single node, across restarts.

use std::time::{SystemTime, UNIX_EPOCH};

use super::*;

#[test]
fn increments_queue_behind_the_open_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = open(&dir.path().join("journal"), &[COUNTER]);
    runtime.send(AgentId(1), b"increment").unwrap();
    runtime.send(AgentId(1), b"increment").unwrap();

    let first = amount_call(&mut runtime, AgentId(1));
    runtime.resume(&first, b"1").unwrap();
    let second = amount_call(&mut runtime, AgentId(1));
    assert_ne!(first.id, second.id);
    assert!(
        matches!(runtime.resume(&first, b"1"), Err(Error::NotWaiting { .. })),
        "a late duplicate answer is refused"
    );
    runtime.resume(&second, b"1").unwrap();
    assert!(runtime.run().unwrap().is_empty());

    assert_eq!(count(&runtime, AgentId(1)), Some("2".into()));
    assert!(
        runtime.resume(&second, b"1").is_err(),
        "nothing waits for a result"
    );
}

#[test]
fn input_sent_again_under_its_request_id_is_taken_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let tallied = |runtime: &Runtime| runtime.state(AgentId(1)).unwrap()["tally"].clone();
    let mut runtime = open(&path, &[&tally()]);
    let (first, second) = (RequestId(1), RequestId(2));
    runtime.send_once(first, AgentId(1), b"one").unwrap();
    runtime.send_once(first, AgentId(1), b"one").unwrap();
    runtime.run().unwrap();
    runtime.send_once(first, AgentId(1), b"one").unwrap();
    runtime.send_once(second, AgentId(1), b"two").unwrap();
    runtime.run().unwrap();
    assert_eq!(tallied(&runtime), "xx");

    drop(runtime);
    let mut runtime = open(&path, &[&tally()]);
    runtime.send_once(second, AgentId(1), b"two").unwrap();
    runtime.run().unwrap();
    assert_eq!(tallied(&runtime), "xx", "remembered across a restart");
    assert!(matches!(
        runtime.send_once(second, AgentId(1), b"other"),
        Err(Error::RequestReused(RequestId(2)))
    ));
}

#[test]
fn restart_while_waiting_loses_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[COUNTER]);
    runtime.send(AgentId(1), b"increment").unwrap();
    runtime.send(AgentId(1), b"increment").unwrap();

    let mut calls = runtime.run().unwrap();
    while !calls.is_empty() {
        // Crash before the answer: the restart must release the same call.
        drop(runtime);
        runtime = open(&path, &[COUNTER]);
        assert_eq!(runtime.run().unwrap(), calls);
        runtime.resume(&calls[0], b"1").unwrap();
        calls = runtime.run().unwrap();
    }
    drop(runtime);
    assert_eq!(
        count(&open(&path, &[COUNTER]), AgentId(1)),
        Some("2".into())
    );
}

#[test]
fn an_agent_is_told_that_its_call_failed_and_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let id = AgentId(1);
    let mut runtime = open(&path, &[&asker()]);
    let ask = |runtime: &mut Runner| {
        runtime.send(id, b"go").unwrap();
        runtime.run().unwrap().remove(0)
    };
    let told = |runtime: &Runner| runtime.state(id).unwrap()["told"].clone();

    let call = ask(&mut runtime);
    assert!(runtime.fail(&call, &"x".repeat(1 << 11)).is_err());
    runtime.fail(&call, "refused").unwrap();
    assert!(
        matches!(runtime.resume(&call, b"1"), Err(Error::NotWaiting { .. })),
        "the agent has its response"
    );
    // The failure is durable before the agent runs, so it hears the same after a crash.
    runtime.propose().unwrap();
    drop(runtime);
    let mut runtime = open(&path, &[&asker()]);
    assert!(runtime.run().unwrap().is_empty());
    assert_eq!(told(&runtime), "Drefused");

    let call = ask(&mut runtime);
    runtime.resume(&call, b"1").unwrap();
    runtime.run().unwrap();
    assert_eq!(told(&runtime), "B1");
    drop(runtime);

    let mut workers = Workers::new(Path::new(WORKER));
    let agent = (id, TENANT, Template::new(&asker()));
    let replay = replay(&path, Partition::ALL, &[agent], &mut workers).unwrap();
    assert!(replay.diverged.is_empty(), "{}", replay.diverged[0]);
    assert_eq!(replay.steps, 4);
}

#[test]
fn a_restart_starts_from_a_snapshot_and_the_entries_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[COUNTER]);
    let event = vec![b'x'; 8 << 10];
    let mut call = None;
    for _ in 0..32 {
        if let Some(call) = call {
            runtime.resume(&call, b"1").unwrap();
        }
        runtime.send(AgentId(1), &event).unwrap();
        call = Some(amount_call(&mut runtime, AgentId(1)));
    }
    assert!(trimmed(&path), "never snapshotted");

    // The invocation left open replays from the snapshot: it waits on the same call.
    drop(runtime);
    let mut runtime = open(&path, &[COUNTER]);
    assert_eq!(count(&runtime, AgentId(1)), Some("31".into()));
    let calls = runtime.run().unwrap();
    assert_eq!(calls, [call.unwrap()]);
    runtime.resume(&calls[0], b"1").unwrap();
    runtime.run().unwrap();
    assert_eq!(count(&runtime, AgentId(1)), Some("32".into()));
}

#[test]
fn a_crash_that_loses_the_stores_last_writes_loses_no_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let store = path.with_extension("store");
    let mut runtime = open(&path, &[COUNTER, COUNTER]);
    let increment = |runtime: &mut Runner, id: AgentId, event: &[u8]| {
        runtime.send(id, event).unwrap();
        let call = amount_call(runtime, id);
        runtime.resume(&call, b"1").unwrap();
        runtime.run().unwrap();
    };
    increment(&mut runtime, AgentId(1), b"increment");
    // Agent 2 fills the journal until it is trimmed behind a snapshot that holds all agent 1
    // wrote. The store is synced first.
    // Trimming one group archives its entries. The shared file only shrinks on a
    // later whole-file rewrite, which this test does not need to force.
    let mut increments = 0;
    while !trimmed(&path) {
        assert!(increments < 16, "the partition never compacted");
        increment(&mut runtime, AgentId(2), &[b'x'; 8 << 10]);
        increments += 1;
    }

    // A crash keeps only what the store has synced, as this copy does.
    let crashed = dir.path().join("crashed");
    fs::copy(&store, &crashed).unwrap();
    increment(&mut runtime, AgentId(2), b"increment");
    drop(runtime);
    fs::rename(&crashed, &store).unwrap();

    let runtime = open(&path, &[COUNTER, COUNTER]);
    assert_eq!(count(&runtime, AgentId(1)), Some("1".into()));
    assert_eq!(
        count(&runtime, AgentId(2)),
        Some((increments + 1).to_string())
    );
}

#[test]
fn a_snapshot_remembers_the_request_ids_taken() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[COUNTER]);
    // Big enough that the partition snapshots it and trims the entry that carried it.
    let event = vec![b'x'; 64 << 10];
    runtime.send_once(RequestId(1), AgentId(1), &event).unwrap();
    amount_call(&mut runtime, AgentId(1));

    drop(runtime);
    let mut runtime = open(&path, &[COUNTER]);
    assert!(matches!(
        runtime.send_once(RequestId(1), AgentId(1), b"other"),
        Err(Error::RequestReused(RequestId(1)))
    ));
}

#[test]
fn a_snapshot_keeps_input_for_an_agent_not_added_yet() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = lone_node(&path, WORKER);
    runtime.send(AgentId(1), &vec![b'x'; 64 << 10]).unwrap();
    runtime.run().unwrap();

    drop(runtime);
    let mut runtime = open(&path, &[COUNTER]);
    amount_call(&mut runtime, AgentId(1));
}

#[test]
fn a_step_journals_its_event_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[COUNTER]);
    let before = fs::metadata(&path).unwrap().len();
    let event = vec![b'x'; 10_000];
    runtime.send(AgentId(1), &event).unwrap();
    amount_call(&mut runtime, AgentId(1));

    // G2.1 applies to the bytes the step appends, excluding file creation and the election.
    let bytes = fs::metadata(&path).unwrap().len() - before;
    let budget = event.len() + b"amount".len() + 256;
    assert!(bytes <= budget as u64, "{bytes} bytes");
}

#[test]
fn trap_fails_the_invocation_and_the_next_one_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[COUNTER]);
    runtime.send(AgentId(1), b"increment").unwrap();
    runtime.send(AgentId(1), b"increment").unwrap();
    let call = amount_call(&mut runtime, AgentId(1));

    // Not a number, so the agent traps.
    runtime.resume(&call, b"many").unwrap();
    let call = amount_call(&mut runtime, AgentId(1));
    runtime.resume(&call, b"1").unwrap();
    runtime.run().unwrap();

    assert_eq!(count(&runtime, AgentId(1)), Some("1".into()));
    drop(runtime);
    assert_eq!(
        count(&open(&path, &[COUNTER]), AgentId(1)),
        Some("1".into()),
        "the journal agrees"
    );
}

#[test]
fn replay_gets_the_same_time_and_random_bytes() {
    let wasm = stamp();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[&wasm]);
    runtime.send(AgentId(1), b"go").unwrap();
    let before = now();
    let calls = runtime.run().unwrap();
    let after = now();

    let (random, time) = calls[0].request.split_at(8);
    let time = i64::from_le_bytes(time.try_into().unwrap());
    assert_ne!(random, [0; 8]);
    assert!((before..=after).contains(&time));

    drop(runtime);
    let mut runtime = open(&path, &[&wasm]);
    assert_eq!(runtime.run().unwrap(), calls);
    runtime.resume(&calls[0], b"").unwrap();
    assert!(runtime.run().unwrap().is_empty());
}

/// Nanoseconds since the Unix epoch, as agents see time.
fn now() -> i64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    i64::try_from(since_epoch.as_nanos()).unwrap()
}

#[test]
fn endless_loop_runs_out_of_fuel_and_fails() {
    let wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func (export "agent_buffer") (param i32) (result i32) (i32.const 0))
            (func (export "agent_step") (result i32)
                (loop $forever (br $forever))
                (i32.const 1)))"#,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = open(&dir.path().join("journal"), &[&wasm]);
    runtime.send(AgentId(1), b"go").unwrap();
    runtime.send(AgentId(1), b"go").unwrap();

    assert!(runtime.run().unwrap().is_empty());
    let state = runtime.state(AgentId(1)).unwrap();
    assert!(state["rt.failed"].ends_with(" failed"));
    assert_eq!(state.len(), 1);
}

#[test]
fn message_arrives_once_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let relay = relay();
    let agents: &[&[u8]] = &[&relay, COUNTER];
    let mut runtime = open(&path, agents);
    let increment = forward(
        runtime.grant(AgentId(1), AgentId(2), TENANT).unwrap(),
        b"increment",
    );
    runtime.send(AgentId(1), &increment).unwrap();
    runtime.send(AgentId(1), &increment).unwrap();

    let mut calls = vec![amount_call(&mut runtime, AgentId(2))];
    while !calls.is_empty() {
        // Crash while the counter waits with a message still queued.
        drop(runtime);
        runtime = open(&path, agents);
        assert_eq!(runtime.run().unwrap(), calls);
        runtime.resume(&calls[0], b"1").unwrap();
        calls = runtime.run().unwrap();
    }
    drop(runtime);
    assert_eq!(count(&open(&path, agents), AgentId(2)), Some("2".into()));
}

#[test]
fn a_template_larger_than_a_pipe_holds_runs() {
    let mut counter = COUNTER.to_vec();
    // A custom section, which changes nothing the module does.
    let mut section = vec![7];
    section.extend(b"padding");
    section.resize(1 << 20, 0);
    counter.push(0);
    let mut len = section.len();
    while len >= 0x80 {
        counter.push(u8::try_from(len & 0x7f).unwrap() | 0x80);
        len >>= 7;
    }
    counter.push(u8::try_from(len).unwrap());
    counter.extend(section);

    let dir = tempfile::tempdir().unwrap();
    let mut runtime = open(&dir.path().join("journal"), &[&counter]);
    runtime.send(AgentId(1), b"increment").unwrap();
    let call = amount_call(&mut runtime, AgentId(1));
    runtime.resume(&call, b"1").unwrap();
    runtime.run().unwrap();
    assert_eq!(count(&runtime, AgentId(1)), Some("1".into()));
}
