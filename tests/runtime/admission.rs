//! What a partition takes in when a tenant sends more than its share of the cores can run.

use super::*;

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
