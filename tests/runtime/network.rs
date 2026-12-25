//! Three node processes on localhost, carrying Raft messages and mail over TCP.

use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use colossal::{Client, Cluster, Node, Reply, Request};
use raft::eraftpb::MessageType;

use super::processes::{Nodes, wait_for};
use super::*;

/// Advances a three-node cluster to quiescence, optionally losing all append requests while
/// delivering heartbeats. This lets a quorum confirm a read while a step remains uncommitted.
fn exchange(nodes: &mut BTreeMap<u64, Node>, drop_appends: bool) {
    for _ in 0..100 {
        let mut messages = Vec::new();
        for node in nodes.values_mut() {
            node.propose().unwrap();
            messages.extend(node.take_messages());
        }
        if messages.is_empty() {
            return;
        }
        for (to, request) in messages {
            if drop_appends
                && matches!(&request, Request::Raft(_, msg) if msg.msg_type() == MessageType::MsgAppend)
            {
                continue;
            }
            nodes.get_mut(&to).unwrap().receive(0, request).unwrap();
        }
    }
    panic!("messages did not settle");
}

#[test]
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn a_read_needs_a_fresh_quorum_and_excludes_speculative_writes() {
    let dir = tempfile::tempdir().unwrap();
    let agent = AgentId(1);
    let cluster = Cluster {
        nodes: (1..=3)
            .map(|id| (id, "127.0.0.1:0".parse().unwrap()))
            .collect(),
        depth: 0,
    };
    let mut nodes = BTreeMap::new();
    for id in 1..=3 {
        let mut node = Node::open(&dir.path().join(id.to_string()), id, cluster.clone()).unwrap();
        node.add(agent, TENANT, &Template::new(&tally())).unwrap();
        nodes.insert(id, node);
    }
    let leader = (0..80)
        .find_map(|_| {
            for node in nodes.values_mut() {
                node.tick().unwrap();
            }
            exchange(&mut nodes, false);
            nodes
                .iter()
                .find_map(|(&id, node)| node.serves(Partition::ALL).map(|_| id))
        })
        .expect("leader");
    let node = nodes.get_mut(&leader).unwrap();
    node.receive(
        1,
        Request::Send {
            request: RequestId(1),
            agent,
            event: b"x".to_vec(),
        },
    )
    .unwrap();
    exchange(&mut nodes, false);
    let node = nodes.get_mut(&leader).unwrap();
    assert_eq!(node.take_replies(), [(1, Reply::Done)]);
    let mut workers = Workers::new(Path::new(WORKER));
    let job = node.take_jobs().unwrap().pop().unwrap();
    node.finish(workers.run(job).unwrap());
    node.propose().unwrap();
    node.receive(2, Request::State(agent)).unwrap();
    node.receive(3, Request::State(agent)).unwrap();
    node.propose().unwrap();
    assert!(node.take_replies().is_empty());
    exchange(&mut nodes, true);

    let node = nodes.get_mut(&leader).unwrap();
    let empty = Reply::State(BTreeMap::new());
    assert_eq!(node.take_replies(), [(2, empty.clone()), (3, empty)]);
    assert!(node.state(agent).unwrap().is_empty());

    // The previous quorum cannot authorize a new request after isolation.
    node.receive(4, Request::State(agent)).unwrap();
    node.propose().unwrap();
    assert!(node.take_replies().is_empty());
    for _ in 0..40 {
        node.tick().unwrap();
        node.propose().unwrap();
        if node.serves(Partition::ALL).is_none() {
            break;
        }
    }
    assert!(matches!(
        node.take_replies().as_slice(),
        [(4, Reply::NotLeader(_))]
    ));
}

#[test]
fn a_lagging_peer_installs_a_multiblock_snapshot_before_confirming_new_writes() {
    multiblock_snapshot(false);
}

#[test]
fn an_elected_leader_can_stream_over_tls_before_its_first_commit() {
    multiblock_snapshot(true);
}

fn multiblock_snapshot(cold: bool) {
    let blocked = AgentId(1);
    let counter = AgentId(2);
    let mut nodes = Nodes::prepare(0, &[(blocked, COUNTER), (counter, &tally())], 1, cold);
    let _silent = nodes.silent_provider();
    let mut nodes = nodes.started();
    let mut client = if cold {
        Client::with_tls(nodes.cluster.clone(), &nodes.dir.path().join("first")).unwrap()
    } else {
        Client::new(nodes.cluster.clone())
    };
    client.send(blocked, b"increment").unwrap();
    let leader = client.leader(blocked).unwrap();
    let mut others = (1..=3).filter(|id| *id != leader);
    let lagging = others.next().unwrap();
    let healthy = others.next().unwrap();
    nodes.kill(lagging);
    // The events stay behind an open invocation in the snapshot. Each makes the leader compact, and
    // it keeps what only the last compaction trimmed.
    client.send(blocked, &vec![1; 2 << 20]).unwrap();
    client.send(blocked, &vec![2; 3 << 20]).unwrap();
    client.send(counter, b"one").unwrap();
    wait_for(&mut client, counter, 1);
    nodes.wait_for_archive(leader, 5 << 20);
    nodes.kill(healthy);
    if cold {
        // The first entry of the new term cannot commit until the voter catches up.
        nodes.kill(leader);
        nodes.restart(leader);
    }
    nodes.restart(lagging);
    // The only other possible voter must now have the snapshot and later entries.
    client.send(counter, b"two").unwrap();
    wait_for(&mut client, counter, 2);
    let store = nodes.data(lagging).join("partition-0.store");
    assert!(store.metadata().unwrap().len() >= 5 << 20);
    assert_eq!(nodes.archived(lagging), 0, "caught up without a snapshot");
}

#[test]
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn restoring_all_voters_preserves_authenticated_retries_and_mail() {
    let relay = AgentId(1);
    let counter = elsewhere(relay);
    let mut nodes =
        Nodes::with_tenants(1, &[(relay, &super::relay()), (counter, &tally())], 1, true);
    let root = nodes.dir.path().to_owned();
    let connect =
        |nodes: &Nodes| Client::with_tls(nodes.cluster.clone(), &root.join("first")).unwrap();
    let mut client = connect(&nodes);
    let handle = client.grant_once(RequestId(1), relay, counter).unwrap();
    let message = forward(handle, b"one");
    client.send_once(RequestId(2), relay, &message).unwrap();
    wait_for(&mut client, counter, 1);
    drop(client);

    // Stop every original voter before copying. Only the restored set may form a quorum.
    for id in 1..=3 {
        nodes.kill(id);
    }
    for id in 1..=3 {
        let data = root.join(id.to_string());
        let original = root.join(format!("original-{id}"));
        let backup = root.join(format!("backup-{id}"));
        fs::rename(&data, &original).unwrap();
        let files = ["journal", "partition-0.store", "partition-1.store"];
        let before = files.map(|name| fs::read(original.join(name)).unwrap());
        colossal::backup(&original, &backup).unwrap();
        colossal::restore(&backup, &data).unwrap();
        for (name, bytes) in files.into_iter().zip(before) {
            let archived = if name == "journal" {
                "journal.backup"
            } else {
                name
            };
            for path in [original.join(name), backup.join(archived), data.join(name)] {
                assert!(fs::read(&path).unwrap() == bytes, "changed {path:?}");
            }
        }
    }
    // Recovery must still check which partition owns a crashed store.
    let swapped = root.join("swapped");
    fs::create_dir(&swapped).unwrap();
    let source = root.join("original-1");
    fs::copy(source.join("journal"), swapped.join("journal")).unwrap();
    for group in 0..2 {
        fs::copy(
            source.join(format!("partition-{group}.store")),
            swapped.join(format!("partition-{}.store", 1 - group)),
        )
        .unwrap();
    }
    let rejected = root.join("rejected");
    assert!(matches!(
        colossal::backup(&swapped, &rejected),
        Err(Error::Corrupt(reason)) if reason.contains("store for group")
    ));
    assert!(!rejected.exists());

    for id in 1..=3 {
        nodes.restart(id);
    }

    let mut client = connect(&nodes);
    wait_for(&mut client, counter, 1);
    assert_eq!(
        client.grant_once(RequestId(1), relay, counter).unwrap(),
        handle
    );
    assert!(matches!(
        client.send_once(RequestId(2), relay, &forward(handle, b"other")),
        Err(Error::Refused(_))
    ));
    client.send_once(RequestId(2), relay, &message).unwrap();
    client
        .send_once(RequestId(3), relay, &forward(handle, b"two"))
        .unwrap();
    wait_for(&mut client, counter, 2);
}

#[test]
fn node_processes_carry_mail_and_outlast_their_leaders() {
    let relay = AgentId(1);
    let counter = elsewhere(relay);
    let mut nodes = Nodes::start(1, &[(relay, &super::relay()), (counter, &super::tally())]);
    let mut client = Client::new(nodes.cluster.clone());
    let handle = client.grant(relay, counter).unwrap();
    let send = |client: &mut Client| {
        for _ in 0..5 {
            client.send(relay, &forward(handle, b"one")).unwrap();
        }
    };
    send(&mut client);
    wait_for(&mut client, counter, 5);

    // The counter's leader dies, and another node takes over.
    let first = client.leader(counter).unwrap();
    nodes.kill(first);
    send(&mut client);
    wait_for(&mut client, counter, 10);

    // It comes back, and the new leader dies: the two left must include it.
    let second = client.leader(counter).unwrap();
    assert_ne!(first, second);
    nodes.restart(first);
    nodes.kill(second);
    send(&mut client);
    wait_for(&mut client, counter, 15);
}

#[test]
fn a_client_soon_leaves_a_leader_that_freezes() {
    let agent = AgentId(1);
    let nodes = Nodes::start(0, &[(agent, &tally())]);
    let mut client = Client::new(nodes.cluster.clone());
    client.send(agent, b"x").unwrap();
    let leader = client.leader(agent).unwrap();
    let process = nodes.running[&leader].id().to_string();
    let mut freeze = Command::new("kill");
    assert!(freeze.args(["-STOP", &process]).status().unwrap().success());
    let start = Instant::now();
    client.send(agent, b"x").unwrap();
    assert!(start.elapsed() < Duration::from_secs(8));
    assert_ne!(client.leader(agent), Some(leader));
    wait_for(&mut client, agent, 2);
}

#[test]
fn a_sender_can_retry_across_client_restarts_and_cannot_queue_unknown_agents() {
    let agent = AgentId(1);
    let nodes = Nodes::start(0, &[(agent, &tally())]);
    let mut first = Client::new(nodes.cluster.clone());
    first.send_once(RequestId(7), agent, b"x").unwrap();
    let handle = first.grant_once(RequestId(9), agent, agent).unwrap();
    drop(first);
    let mut next = Client::new(nodes.cluster.clone());
    assert_eq!(next.grant_once(RequestId(9), agent, agent).unwrap(), handle);
    assert!(matches!(
        next.grant_once(RequestId(7), agent, agent),
        Err(Error::Refused(_))
    ));
    next.send_once(RequestId(7), agent, b"x").unwrap();
    assert!(matches!(
        next.send_once(RequestId(7), agent, b"y"),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        next.send(AgentId(2), b"x"),
        Err(Error::Refused(_))
    ));
    next.send_once(RequestId(8), agent, b"x").unwrap();
    wait_for(&mut next, agent, 2);
}

#[test]
fn a_client_hears_that_its_tenant_has_too_much_waiting() {
    let mut nodes = Nodes::prepare(0, &[(AgentId(1), COUNTER)], 1, false);
    // Agent 1 waits on its call, and what is sent to it queues.
    let _silent = nodes.silent_provider();
    let nodes = nodes.started();
    let mut client = Client::new(nodes.cluster.clone());
    let event = vec![0; MIB_PAYLOAD];
    let taken = (0..32)
        .take_while(|_| client.send(AgentId(1), &event).is_ok())
        .count();
    assert_eq!(taken, 16);
    assert!(matches!(client.send(AgentId(1), &event), Err(Error::Busy)));
}

#[test]
fn an_agent_whose_call_a_node_cannot_make_is_told_and_goes_on() {
    let agent = AgentId(1);
    // Its tenant has no endpoints.
    let nodes = Nodes::start(0, &[(agent, &asker())]);
    let mut client = Client::new(nodes.cluster.clone());
    client.send(agent, b"go").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let told = loop {
        if let Some(told) = client.state(agent).unwrap().remove("told") {
            break told;
        }
        assert!(Instant::now() < deadline, "never told");
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(told, "Dno configured endpoint");
}
