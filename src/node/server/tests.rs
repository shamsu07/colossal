use std::io::Read;

use super::*;
use crate::AgentId;

#[test]
fn queue_samples_report_the_charged_bytes_without_the_event() {
    use crate::{Cluster, Template, TenantId};

    let dir = tempfile::tempdir().unwrap();
    let cluster = Cluster {
        depth: 0,
        nodes: BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]),
    };
    let mut node = Node::open(dir.path(), 1, cluster).unwrap();
    let id = AgentId(1);
    node.add(id, TenantId(1), &Template::new(b"")).unwrap();
    node.runtime(id).campaign().unwrap();
    node.propose().unwrap();
    node.runtime(id).send(id, b"private").unwrap();
    let mut sample = Vec::new();
    node.write_queues(&mut sample).unwrap();
    let sample = String::from_utf8(sample).unwrap();
    let (timestamp, fields) = sample
        .strip_prefix("queue unix_ms=")
        .unwrap()
        .split_once(' ')
        .unwrap();
    assert!(timestamp.parse::<u64>().is_ok());
    assert_eq!(fields, "node=1 partition=0 serving=true bytes=135\n");
}

#[test]
fn journal_samples_count_shared_syncs_and_reset() {
    use crate::Cluster;

    let dir = tempfile::tempdir().unwrap();
    let cluster = Cluster {
        depth: 1,
        nodes: BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]),
    };
    let mut node = Node::open(dir.path(), 1, cluster).unwrap();
    let mut log = Vec::new();
    node.write_syncs(&mut log).unwrap();
    assert!(log.is_empty());
    node.journal.as_mut().unwrap().sample = Some(JournalSample::default());
    for runtime in node.partitions.values_mut() {
        runtime.campaign().unwrap();
    }
    node.propose().unwrap();
    node.write_syncs(&mut log).unwrap();
    let sample = String::from_utf8(log).unwrap();
    assert!(sample.starts_with("journal unix_ms="));
    assert!(sample.contains(" node=1 bytes="));
    assert!(!sample.contains(" bytes=0 "));
    assert!(sample.contains(" appends=1 "));
    assert!(sample.contains(" compactions=0 syncs=1 "));

    node.propose().unwrap();
    let mut log = Vec::new();
    node.write_syncs(&mut log).unwrap();
    assert!(String::from_utf8(log).unwrap().ends_with(
        "bytes=0 appends=0 append_us=0 compactions=0 syncs=0 sync_us=0 max_sync_us=0 rewrites=0\n"
    ));
}

#[test]
fn a_replaced_leader_drops_its_scan_before_reading_the_closed_store() {
    use crate::Partition;
    use raft::eraftpb::{ConfState, Message, Snapshot, SnapshotMetadata};

    let dir = tempfile::tempdir().unwrap();
    let group = Partition::ALL;
    let mut node = crate::node::tests::elected_nodes(dir.path())
        .into_values()
        .find(|n| n.serves(group).is_some())
        .unwrap();
    let term = node.serves(group).unwrap();
    let peer = (1..=3).find(|id| *id != node.id).unwrap();
    let mut server = Server::bind(node.id, &node.cluster.nodes, None).unwrap();
    let socket = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
    server.listener.set_nonblocking(false).unwrap();
    let (mut reader, _) = server.listener.accept().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    server
        .peers
        .insert(peer, server.connection(socket, Some(peer)).unwrap());

    let mut message = Message {
        from: node.id,
        to: peer,
        term,
        snapshot: Some(Snapshot {
            data: Vec::new(),
            metadata: Some(SnapshotMetadata {
                conf_state: Some(ConfState::from((vec![1, 2, 3], vec![]))),
                index: 1000,
                term,
            }),
        }),
        ..Message::default()
    };
    message.set_msg_type(MessageType::MsgSnapshot);
    let runtime = node.partitions.get_mut(&group).unwrap();
    let mut scan = Outgoing::start(
        group,
        Box::new(message.clone()),
        runtime.store_mut().unwrap().rows().unwrap(),
    )
    .unwrap();
    scan.next().unwrap();
    server.outgoing = Some(scan);

    message.term += 1;
    message.from = peer;
    message.to = node.id;
    let stage = runtime.store().unwrap().stage().unwrap();
    runtime.receive_staged(message, stage).unwrap();
    node.propose().unwrap();
    assert_eq!(node.journal.as_ref().unwrap().store_range(0), (1000, 1000));
    server.send(&mut node).unwrap();
    assert!(server.outgoing.is_none());
    assert_eq!(reader.read(&mut [0]).unwrap(), 0, "sent an obsolete block");
}
