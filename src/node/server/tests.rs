use std::io::Read;

use raft::eraftpb::{ConfState, Message, Snapshot, SnapshotMetadata};

use super::*;
use crate::node::connection::MAX_FRAME;
use crate::record::{read_frame, write_frame};
use crate::{AgentId, Partition};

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

/// A leader connected to a follower that is about to need its snapshot, the other end of the
/// connection, and the message that sends it.
fn sender(dir: &Path) -> (Node, Server, TcpStream, Message) {
    let group = Partition::ALL;
    let node = crate::node::tests::elected_nodes(dir)
        .into_values()
        .find(|n| n.serves(group).is_some())
        .unwrap();
    let term = node.serves(group).unwrap();
    let peer = (1..=3).find(|id| *id != node.id).unwrap();
    let mut server = Server::bind(node.id, &node.cluster.nodes, None).unwrap();
    let socket = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
    server.listener.set_nonblocking(false).unwrap();
    let (reader, _) = server.listener.accept().unwrap();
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
    (node, server, reader, message)
}

/// A machine that loses power leaves its connections open.
#[test]
fn a_peer_that_goes_silent_is_dialled_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, mut server, _silent, mut message) = sender(dir.path());
    server.listener.set_nonblocking(true).unwrap();
    let peer = message.to;
    let start = Instant::now();
    server.peers.get_mut(&peer).unwrap().heard = start;

    let mut stream = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
    (message.from, message.to) = (peer, node.id);
    message.snapshot = None;
    message.set_msg_type(MessageType::MsgHeartbeatResponse);
    let request = Request::Raft(Partition::ALL, Box::new(message));
    write_frame(&mut stream, &request.encode()).unwrap();
    while server.peers[&peer].heard == start {
        assert!(start.elapsed() < SILENCE);
        server.wait(std::iter::empty(), start + SILENCE).unwrap();
        server.receive(&mut node).unwrap();
    }

    let long_ago = Instant::now().checked_sub(SILENCE).unwrap();
    server.peers.get_mut(&peer).unwrap().heard = long_ago;
    server.receive(&mut node).unwrap();
    assert!(server.peers.is_empty());

    let returned = TcpListener::bind("127.0.0.1:0").unwrap();
    server.nodes.insert(peer, returned.local_addr().unwrap());
    server.connect(peer);
    let _accepted = returned.accept().unwrap();
    server.receive(&mut node).unwrap();
    assert!(server.peers.contains_key(&peer));
}

/// Otherwise an entry waits for the leader's disk before a follower's can start.
#[test]
fn a_leader_sends_entries_while_its_disk_is_busy() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, server, mut follower, _) = sender(dir.path());
    server.listener.set_nonblocking(true).unwrap();
    let mut client = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
    client.set_read_timeout(Some(SILENCE)).unwrap();
    let (finish, finished) = std::sync::mpsc::channel::<()>();
    let finished = std::sync::Mutex::new(finished);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let grant = Request::Grant {
                holder: AgentId(1),
                target: AgentId(1),
            };
            // One more than can be at the disk.
            for _ in 0..=writer::SYNCS {
                write_frame(&mut client, &grant.encode()).unwrap();
                loop {
                    let frame = read_frame(&mut follower, MAX_FRAME).unwrap();
                    if let Ok(Request::Raft(_, message)) = Request::decode(&frame)
                        && !message.entries.is_empty()
                    {
                        break;
                    }
                }
            }
            let reply = read_frame(&mut client, MAX_FRAME).unwrap();
            assert_eq!(Reply::decode(&reply).unwrap(), Reply::Pending);
            drop(finish);
        });
        let stopped = Writer::run(
            |_| {
                let _ = finished.lock().unwrap().recv();
                Err(Error::Stopped)
            },
            |writer| {
                let gateways = Gateways::new(Path::new("none"));
                node.run_server(server, Path::new("none"), gateways, writer)
            },
        );
        assert!(matches!(stopped, Err(Error::Stopped)));
    });
}

#[test]
fn a_client_hears_once_a_round_that_its_answer_is_to_come() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, mut server, _follower, _) = sender(dir.path());
    server.listener.set_nonblocking(true).unwrap();
    let address = server.listener.local_addr().unwrap();
    let [mut granting, mut reading, mut sending, quiet] = [(); 4].map(|()| {
        let client = TcpStream::connect(address).unwrap();
        client.set_read_timeout(Some(SILENCE)).unwrap();
        client
    });
    let grant = Request::Grant {
        holder: AgentId(1),
        target: AgentId(1),
    };
    let mut request = Vec::new();
    write_frame(&mut request, &grant.encode()).unwrap();
    granting.write_all(&request.repeat(2)).unwrap();
    let read = Request::State(AgentId(1));
    write_frame(&mut reading, &read.encode()).unwrap();
    sending.write_all(&request[..9]).unwrap();
    let deadline = Instant::now() + SILENCE;
    while node.tokens < 3 || !server.accepted.values().any(Connection::is_receiving) {
        assert!(Instant::now() < deadline);
        server.wait(std::iter::empty(), deadline).unwrap();
        server.receive(&mut node).unwrap();
    }

    server.send_pending(&node);
    server.send_replies((1..=4).map(|id| (id, Reply::Done)));
    let next = |mut client: &TcpStream| {
        let frame = read_frame(&mut client, MAX_FRAME).unwrap();
        Reply::decode(&frame).unwrap()
    };
    for client in [&granting, &reading, &sending] {
        assert_eq!(next(client), Reply::Pending);
    }
    for client in [&granting, &reading, &sending, &quiet] {
        assert_eq!(next(client), Reply::Done);
    }
}

#[test]
fn a_snapshot_waits_until_the_store_has_synced() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, mut server, _reader, message) = sender(dir.path());
    let group = Partition::ALL;
    let mut send = |node: &mut Node| {
        let request = Request::Raft(group, Box::new(message.clone()));
        node.messages.push((message.to, request));
        server.send(node).unwrap();
        server.outgoing.is_some()
    };
    let store = node.partitions.get_mut(&group).unwrap().store_mut();
    let syncing = store.unwrap().checkpoint(0);
    assert!(!send(&mut node));
    drop(syncing);
    assert!(send(&mut node));
}

#[test]
fn a_replaced_leader_drops_its_scan_before_reading_the_closed_store() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, mut server, mut reader, mut message) = sender(dir.path());
    let group = Partition::ALL;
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
    message.from = message.to;
    message.to = node.id;
    let stage = runtime.store().unwrap().stage().unwrap();
    runtime.receive_staged(message, stage).unwrap();
    node.propose().unwrap();
    assert_eq!(node.journal.as_ref().unwrap().store_range(0), (1000, 1000));
    server.send(&mut node).unwrap();
    assert!(server.outgoing.is_none());
    assert_eq!(reader.read(&mut [0]).unwrap(), 0, "sent an obsolete block");
}
