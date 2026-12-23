//! Failure boundaries between admission, commitment, execution and recovery.

use super::*;

/// A group with the same agent on each replica. Only the leader runs the agent.
fn group(
    dir: &Path,
    members: &[u64],
    partition: Partition,
    template: &Template,
) -> BTreeMap<u64, Runtime> {
    let mut nodes = BTreeMap::new();
    for &id in members {
        let mut node = Runtime::open(&dir.join(id.to_string()), partition, id, members).unwrap();
        node.add(AgentId(1), TENANT, template).unwrap();
        nodes.insert(id, node);
    }
    nodes.get_mut(&1).unwrap().campaign().unwrap();
    replicate(&mut nodes, members);
    nodes
}

/// Drop messages outside `members` and keep the payload of any snapshot delivered.
fn replicate(nodes: &mut BTreeMap<u64, Runtime>, members: &[u64]) -> Vec<(u64, u64, Vec<u8>)> {
    let mut snapshots = Vec::new();
    for _ in 0..100 {
        let sent: Vec<_> = nodes
            .values_mut()
            .flat_map(Runtime::take_messages)
            .collect();
        if sent.is_empty() {
            return snapshots;
        }
        for msg in sent {
            if members.contains(&msg.from) && members.contains(&msg.to) {
                if let Some(snapshot) = &msg.snapshot {
                    snapshots.push((msg.from, msg.to, snapshot.data.clone()));
                }
                nodes.get_mut(&msg.to).unwrap().receive(msg).unwrap();
            }
        }
    }
    panic!("replication did not settle");
}

#[test]
fn resend_cannot_spend_a_sequence_number_before_commit() {
    let dir = tempfile::tempdir().unwrap();
    let source = AgentId(1);
    let left = Partition::of(source, 1);
    let dest = (2..100).map(AgentId).find(|&id| !left.holds(id)).unwrap();
    let mut workers = Workers::new(Path::new(WORKER));
    let members = [1, 2, 3];
    let mut nodes = group(dir.path(), &members, left, &Template::new(&relay()));
    let sender = nodes.get_mut(&1).unwrap();
    let handle = sender.grant(source, dest, TENANT).unwrap();
    sender.propose().unwrap();
    replicate(&mut nodes, &members);

    // Node 1 still believes it leads, but its next proposals cannot reach a quorum.
    let sender = nodes.get_mut(&1).unwrap();
    sender.send(source, &forward(handle, b"discarded")).unwrap();
    sender.propose().unwrap();
    sender.run(&mut workers).unwrap();
    assert!(sender.take_mail().is_empty());
    sender.tick().unwrap();
    sender.resend();
    assert!(sender.take_mail().is_empty());

    // A receiver that saw the discarded message would drop the committed one as a duplicate.
    nodes.get_mut(&2).unwrap().campaign().unwrap();
    replicate(&mut nodes, &[2, 3]);
    let sender = nodes.get_mut(&2).unwrap();
    sender.send(source, &forward(handle, b"committed")).unwrap();
    sender.run(&mut workers).unwrap();
    replicate(&mut nodes, &[2, 3]);
    let sender = nodes.get_mut(&2).unwrap();
    let sent = sender.take_mail();
    assert_eq!(
        sent,
        [Mail::Message {
            from: left,
            to: Partition::of(dest, 1),
            seq: 1,
            agent: dest,
            letter: Letter::Sent {
                sender: source,
                handle,
                message: b"committed".to_vec(),
            },
        }]
    );
    sender.resend();
    assert_eq!(sender.take_mail(), sent);
}

#[test]
fn a_restored_leader_forwards_the_same_snapshot_once_per_hop() {
    let dir = tempfile::tempdir().unwrap();
    let id = AgentId(1);
    let members = [1, 2, 3, 4, 5];
    let mut nodes = group(
        dir.path(),
        &members,
        Partition::ALL,
        &Template::new(&tally()),
    );
    let mut workers = Workers::new(Path::new(WORKER));
    // Enough to compact twice, since a leader keeps what only the last compaction trimmed.
    let events = 18;
    for _ in 0..events {
        let leader = nodes.get_mut(&1).unwrap();
        leader.send(id, &[b'z'; 8 << 10]).unwrap();
        leader.run(&mut workers).unwrap();
        replicate(&mut nodes, &[1, 2, 3]);
    }
    assert!(trimmed(&dir.path().join("1")));

    // Node 4 first catches up from 1, then becomes leader and supplies node 5.
    let mut snapshots = Vec::new();
    for (from, to, online) in [(1, 4, &members[..4]), (4, 5, &members[..])] {
        if from == 4 {
            nodes.get_mut(&4).unwrap().campaign().unwrap();
            replicate(&mut nodes, &members[..4]);
        }
        assert!(nodes[&from].is_serving());
        for _ in 0..12 {
            nodes.get_mut(&from).unwrap().tick().unwrap();
            snapshots.extend(replicate(&mut nodes, online));
            if nodes[&to]
                .state(id)
                .unwrap()
                .get("tally")
                .is_some_and(|v| v.len() == events)
            {
                break;
            }
        }
        assert_eq!(nodes[&to].state(id).unwrap()["tally"], "x".repeat(events));
    }
    let [(1, 4, original), (4, 5, forwarded)] = snapshots.as_slice() else {
        panic!("expected a snapshot on both hops");
    };
    assert_eq!(original, forwarded, "the store must be included only once");
}

/// Force a snapshot without running agent 1 or completing any outstanding job.
fn compact(runtime: &mut Runner, path: &Path) {
    runtime.send(AgentId(2), &vec![0; 70 << 10]).unwrap();
    runtime.propose().unwrap();
    assert!(trimmed(path));
}

#[test]
fn a_compacted_journal_cannot_recreate_a_missing_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[&tally()]);
    runtime.send(AgentId(1), b"go").unwrap();
    runtime.run().unwrap();
    assert_eq!(runtime.state(AgentId(1)).unwrap()["tally"], "x");
    compact(&mut runtime, &path);
    drop(runtime);

    let store = path.with_extension("store");
    fs::rename(&store, dir.path().join("saved-store")).unwrap();
    assert!(matches!(
        Runtime::open(&path, Partition::ALL, 1, &[1]),
        Err(Error::Corrupt(_))
    ));
    assert!(!store.exists());
}

#[test]
fn replay_cannot_verify_a_missing_journal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing");
    let result = replay(
        &path,
        Partition::ALL,
        &[(AgentId(1), TENANT, Template::new(COUNTER))],
        &mut Workers::new(Path::new(WORKER)),
    );
    assert!(matches!(result, Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound));
    assert!(!path.exists());
}

#[test]
fn a_received_result_survives_a_restart_before_the_worker_finishes() {
    let id = AgentId(1);
    for job_started in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = open(&path, &[COUNTER]);
        runtime.send(id, b"go").unwrap();
        let call = amount_call(&mut runtime, id);
        runtime.resume(&call, b"7").unwrap();
        runtime.propose().unwrap();
        if job_started {
            assert_eq!(runtime.take_jobs().unwrap().len(), 1);
            compact(&mut runtime, &path);
        }
        drop(runtime);

        let mut restored = open(&path, &[COUNTER]);
        assert!(matches!(
            restored.resume(&call, b"8"),
            Err(Error::NotWaiting { .. })
        ));
        assert!(restored.run().unwrap().is_empty(), "call reissued");
        assert_eq!(count(&restored, id).as_deref(), Some("7"));
    }
}

#[test]
fn an_open_invocation_keeps_its_tenant_and_module_after_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let id = AgentId(1);
    let mut runtime = open(&path, &[COUNTER]);
    runtime.send(id, b"go").unwrap();
    let original = amount_call(&mut runtime, id);
    compact(&mut runtime, &path);
    drop(runtime);

    let mut restored = lone_node(&path, WORKER);
    for (tenant, module) in [
        (TenantId(2), Template::new(COUNTER)),
        (TENANT, Template::new(&tally())),
    ] {
        assert!(matches!(
            restored.add(id, tenant, &module),
            Err(Error::Revision(agent)) if agent == id
        ));
    }
    restored.add(id, TENANT, &Template::new(COUNTER)).unwrap();
    assert_eq!(amount_call(&mut restored, id), original);
}

#[test]
fn a_claim_needs_a_quorum_and_prevents_replacement_after_failover() {
    let dir = tempfile::tempdir().unwrap();
    let id = AgentId(1);
    let members = [1, 2, 3];
    let mut nodes = group(
        dir.path(),
        &members,
        Partition::ALL,
        &Template::new(COUNTER),
    );
    let mut workers = Workers::new(Path::new(WORKER));
    let leader = nodes.get_mut(&1).unwrap();
    leader.send(id, b"increment").unwrap();
    assert!(leader.run(&mut workers).unwrap().is_empty());
    replicate(&mut nodes, &members);
    let leader = nodes.get_mut(&1).unwrap();
    let calls = leader.propose().unwrap();
    let [call] = calls.as_slice() else {
        panic!("expected one call")
    };
    leader.claim_call(call, 41).unwrap();
    leader.propose().unwrap();
    assert!(leader.take_receipts().is_empty());
    assert!(leader.claim_call(call, 42).is_err());
    replicate(&mut nodes, &members);
    assert_eq!(
        nodes.get_mut(&1).unwrap().take_receipts(),
        [Receipt::Committed(41)]
    );

    // The old host can send now, but its response is lost. A new leader can only
    // reconcile this attempt, even if the old host never got as far as sending it.
    nodes.get_mut(&2).unwrap().campaign().unwrap();
    replicate(&mut nodes, &[2, 3]);
    let next = nodes.get_mut(&2).unwrap();
    assert!(next.propose().unwrap().is_empty());
    assert_eq!(next.uncertain_call(id).unwrap().as_ref(), Some(call));
    assert!(next.claim_call(call, 43).is_err());
    next.resume(call, b"5").unwrap();
    next.propose().unwrap();
    replicate(&mut nodes, &[2, 3]);
    nodes.get_mut(&2).unwrap().run(&mut workers).unwrap();
    replicate(&mut nodes, &[2, 3]);
    for replica in [2, 3] {
        assert_eq!(nodes[&replica].state(id).unwrap()["count"], "5");
    }
}

#[test]
fn an_uncertain_call_stays_paused_across_compaction_until_reconciled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let id = AgentId(1);
    let mut runtime = open(&path, &[COUNTER]);
    runtime.send(id, b"increment").unwrap();
    let call = amount_call(&mut runtime, id);
    let mut wrong = call.clone();
    wrong.request.push(1);
    assert!(matches!(
        runtime.mark_uncertain(&wrong),
        Err(Error::NotWaiting { .. })
    ));
    runtime.mark_uncertain(&call).unwrap();
    compact(&mut runtime, &path);
    drop(runtime);

    let mut runtime = open(&path, &[COUNTER]);
    assert!(runtime.run().unwrap().is_empty());
    assert_eq!(runtime.uncertain_call(id).unwrap().as_ref(), Some(&call));
    runtime.resume(&call, b"7").unwrap();
    runtime.propose().unwrap();
    drop(runtime);
    let mut runtime = open(&path, &[COUNTER]);
    assert!(runtime.uncertain_call(id).unwrap().is_none());
    assert!(runtime.run().unwrap().is_empty());
    assert_eq!(count(&runtime, id).as_deref(), Some("7"));
}

#[test]
fn a_grant_retry_returns_the_original_handle_after_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let holder = AgentId(1);
    let target = AgentId(3);
    let request = RequestId(7);
    let mut runtime = open(&path, &[&relay()]);
    let handle = runtime.grant_once(request, holder, target, TENANT).unwrap();
    compact(&mut runtime, &path);
    drop(runtime);

    let mut restored = open(&path, &[&relay()]);
    assert_eq!(
        restored
            .grant_once(request, holder, target, TENANT)
            .unwrap(),
        handle
    );
    assert!(matches!(
        restored.grant_once(request, holder, AgentId(4), TENANT),
        Err(Error::RequestReused(id)) if id == request
    ));
    assert!(matches!(
        restored.send_once(request, holder, b"other"),
        Err(Error::RequestReused(id)) if id == request
    ));
}
