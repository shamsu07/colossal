//! What a partition takes in when a tenant sends more than its share of the cores can run.

use super::cluster::{Cluster, all};
use super::*;

#[test]
fn an_invocation_that_never_finishes_releases_its_queue_and_replays() {
    let wasm = wat::parse_str(
        r#"(module
          (import "rt" "call" (func $call (param i32 i32)))
          (import "rt" "kv_put" (func $put (param i32 i32 i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "badgood")
          (func (export "agent_buffer") (param i32) (result i32) (i32.const 16))
          (func (export "agent_step") (result i32)
            (if (i32.eq (i32.load8_u (i32.const 17)) (i32.const 42)) (then
              (call $put (i32.const 3) (i32.const 4) (i32.const 3) (i32.const 4))
              (return (i32.const 1))))
            (call $put (i32.const 0) (i32.const 3) (i32.const 0) (i32.const 3))
            (call $call (i32.const 0) (i32.const 3))
            (i32.const 0)))"#,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let id = AgentId(1);
    let mut runtime = open(&path, &[&wasm]);
    runtime.send(id, b"loop").unwrap();
    runtime.send(id, b"*").unwrap();
    for step in 1..64 {
        let mut calls = runtime.run().unwrap();
        assert_eq!(calls.len(), 1, "step {step}");
        runtime.resume(&calls.remove(0), b"again").unwrap();
        if step == 32 {
            runtime.propose().unwrap();
            drop(runtime);
            runtime = open(&path, &[&wasm]);
        }
    }
    assert!(runtime.run().unwrap().is_empty());
    drop(runtime);
    let mut restored = open(&path, &[&wasm]);
    assert!(restored.run().unwrap().is_empty());
    let state = restored.state(id).unwrap();
    assert_eq!(state["good"], "good");
    assert!(state["rt.failed"].ends_with(" refused"));
    assert_eq!(state.len(), 2, "no writes of the first event");
    drop(restored);
    let mut workers = Workers::new(Path::new(WORKER));
    let agents = [(id, TENANT, Template::new(&wasm))];
    let result = replay(&path, Partition::ALL, &agents, &mut workers).unwrap();
    assert_eq!(result.steps, 65);
    assert!(result.diverged.is_empty());
}

#[test]
fn jobs_leave_in_bounded_waves_and_answers_free_slots() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = lone_node(&dir.path().join("journal"), WORKER);
    let template = Template::new(COUNTER);
    for id in 1..=20 {
        runtime.add(AgentId(id), TenantId(id), &template).unwrap();
        runtime.send(AgentId(id), b"input").unwrap();
    }
    let mut jobs = runtime.take_jobs().unwrap();
    assert_eq!(jobs.len(), 16);
    assert!(runtime.take_jobs().unwrap().is_empty());
    let answer = runtime.workers.run(jobs.pop().unwrap()).unwrap();
    runtime.finish(answer);
    assert_eq!(runtime.take_jobs().unwrap().len(), 1);
}

#[test]
fn aggregate_admission_covers_parked_input_and_otherwise_empty_tenants() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = lone_node(&dir.path().join("journal"), WORKER);
    let template = Template::new(COUNTER);
    for id in 1..=3 {
        runtime.add(AgentId(id), TenantId(id), &template).unwrap();
    }
    // Three full aggregate envelopes. The third agent has no owner yet.
    let payload = vec![0; (16 << 20) - 128];
    for id in [1, 2, 4] {
        runtime.send(AgentId(id), &payload).unwrap();
    }
    assert!(matches!(runtime.send(AgentId(3), b""), Err(Error::Busy)));
    runtime.add(AgentId(4), TenantId(4), &template).unwrap();
    assert!(matches!(runtime.send(AgentId(3), b""), Err(Error::Busy)));
}

#[test]
fn admission_charges_the_entire_event_across_agents_of_one_tenant() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = open(&dir.path().join("journal"), &[COUNTER, COUNTER]);
    let full = (16 << 20) - 32;
    let payload = vec![0; full + 1];
    assert!(matches!(
        runtime.send(AgentId(1), &payload),
        Err(Error::Busy)
    ));

    // With room for an empty envelope, even one payload byte is too much.
    runtime.send(AgentId(1), &payload[..full - 32]).unwrap();
    assert!(matches!(
        runtime.send_once(RequestId(7), AgentId(2), b"x"),
        Err(Error::Busy)
    ));
    runtime.send_once(RequestId(7), AgentId(2), b"").unwrap();
    assert!(matches!(runtime.send(AgentId(1), b""), Err(Error::Busy)));
}

#[test]
fn a_tenant_with_a_full_backlog_is_refused_new_input_but_not_results() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = lone_node(&dir.path().join("journal"), WORKER);
    runtime
        .add(AgentId(1), TENANT, &Template::new(COUNTER))
        .unwrap();
    runtime
        .add(AgentId(2), TenantId(2), &Template::new(COUNTER))
        .unwrap();
    let event = vec![0; MIB_PAYLOAD];
    runtime.send(AgentId(1), &event).unwrap();
    let call = amount_call(&mut runtime, AgentId(1));

    // Agent 1 waits on its call, so what is sent to it queues behind, up to 16 MiB in all.
    let taken = (0..32)
        .take_while(|_| runtime.send(AgentId(1), &event).is_ok())
        .count();
    assert_eq!(taken, 15);
    assert!(matches!(
        runtime.send_once(RequestId(7), AgentId(1), b"increment"),
        Err(Error::Busy)
    ));

    // Another tenant's input still goes in, as does the result agent 1 waits on, which ends its
    // first invocation and makes room.
    runtime.send(AgentId(2), b"increment").unwrap();
    runtime.resume(&call, b"1").unwrap();
    runtime.run().unwrap();
    assert_eq!(count(&runtime, AgentId(1)), Some("1".into()));
    runtime.send(AgentId(1), &event).unwrap();
}

#[test]
fn a_leader_deposed_and_reelected_counts_its_backlog_once() {
    let mut cluster = Cluster::new();
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);
    let event = vec![0; MIB_PAYLOAD];
    cluster.node(1).send(AgentId(1), &event).unwrap();
    cluster.node(1).run().unwrap();
    cluster.settle(all);

    // Losing the lead, node 1 applies its log again from the start.
    cluster.node(2).campaign().unwrap();
    cluster.settle(all);
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);
    let taken = (0..32)
        .take_while(|_| cluster.node(1).send(AgentId(1), &event).is_ok())
        .count();
    assert_eq!(taken, 15);
}

#[test]
fn a_message_for_a_tenant_with_a_full_backlog_bounces_back_to_its_sender() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = lone_node(&dir.path().join("journal"), WORKER);
    runtime
        .add(AgentId(1), TENANT, &Template::new(&relay()))
        .unwrap();
    runtime
        .add(AgentId(2), TenantId(2), &Template::new(COUNTER))
        .unwrap();
    let handle = runtime.grant(AgentId(1), AgentId(2), TenantId(2)).unwrap();
    let call = fill_backlog(&mut runtime, AgentId(2));

    runtime
        .send(AgentId(1), &forward(handle, b"first"))
        .unwrap();
    assert!(runtime.run().unwrap().is_empty());
    assert_eq!(bounced(&runtime, AgentId(1)), Some("first".into()));

    // The call's result ends the counter's first invocation, which makes room.
    runtime.resume(&call, b"1").unwrap();
    runtime.run().unwrap();
    runtime
        .send(AgentId(1), &forward(handle, b"second"))
        .unwrap();
    runtime.run().unwrap();
    assert_eq!(bounced(&runtime, AgentId(1)), Some("first".into()));
}
