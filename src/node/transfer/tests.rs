use raft::eraftpb::{ConfState, Snapshot, SnapshotMetadata};
use std::path::Path;

use super::*;
use crate::journal::Write;
use crate::node::writer;
use crate::store::Store;
use crate::{Cluster, State};

fn open(path: &Path) -> Node {
    let cluster = Cluster {
        nodes: (1..=3)
            .map(|id| (id, "127.0.0.1:0".parse().unwrap()))
            .collect(),
        depth: 0,
    };
    let mut node = Node::open(path, 2, cluster).unwrap();
    node.partitions
        .get_mut(&Partition::ALL)
        .unwrap()
        .stream_snapshots();
    node
}

fn snapshot() -> Message {
    let mut message = Message {
        from: 1,
        to: 2,
        term: 7,
        snapshot: Some(Snapshot {
            data: Vec::new(),
            metadata: Some(SnapshotMetadata {
                conf_state: Some(ConfState::from((vec![1, 2, 3], vec![]))),
                index: 31,
                term: 7,
            }),
        }),
        ..Message::default()
    };
    message.set_msg_type(MessageType::MsgSnapshot);
    message
}

fn sender(store: &mut Store) -> Outgoing {
    Outgoing::start(Partition::ALL, Box::new(snapshot()), store.rows().unwrap()).unwrap()
}

#[test]
fn a_stalled_peer_releases_both_transfer_slots() {
    let dir = tempfile::tempdir().unwrap();
    let mut node = open(dir.path());
    let runtime = node.partitions.get_mut(&Partition::ALL).unwrap();
    let mut sender = sender(runtime.store_mut().unwrap());
    let mut receiver = Incoming::default();
    let first = sender.next().unwrap().0;
    receiver.receive(1, &first, &node, None).unwrap();
    sender.updated -= TIMEOUT;
    receiver.0.as_mut().unwrap().updated -= TIMEOUT;
    assert!(sender.expired());
    receiver.expire();
    assert!(receiver.0.is_none());
    receiver.receive(2, &first, &node, None).unwrap();
    assert_eq!(receiver.0.unwrap().connection, 2);
}

#[test]
fn interrupted_streams_never_splice_peers_or_publish_partial_rows() {
    let dir = tempfile::tempdir().unwrap();
    let node = open(dir.path());
    let mut source = Store::open(&dir.path().join("source"), 8, 0, 0, 0).unwrap();
    let state = State::from([("é".into(), "v".repeat(CHUNK * 2))]);
    source.write(31, vec![(AgentId(9), state.clone())]).unwrap();
    let mut sender = sender(&mut source);
    let mut receiver = Incoming::default();
    let mut frames = Vec::new();
    loop {
        let (block, done) = sender.next().unwrap();
        frames.push(block);
        if done {
            break;
        }
    }
    assert_eq!(frames.len(), 5);
    let receive = |rx: &mut Incoming, id, i: usize| rx.receive(id, &frames[i], &node, None);
    assert!(receive(&mut receiver, 1, 0).unwrap().is_none());
    assert!(receive(&mut receiver, 2, 1).unwrap().is_none());
    assert!(receive(&mut receiver, 1, 2).is_err());
    receiver.close(1);
    assert!(receive(&mut receiver, 2, 4).unwrap().is_none());
    for i in 0..4 {
        assert!(receive(&mut receiver, 2, i).unwrap().is_none());
    }
    let (partition, message, stage) = receive(&mut receiver, 2, 4).unwrap().unwrap();
    assert_eq!(message, snapshot());
    let mut node = node;
    let runtime = node.partitions.get_mut(&partition).unwrap();
    runtime.receive_staged(message, stage).unwrap();
    assert!(
        runtime
            .store()
            .unwrap()
            .state(AgentId(9))
            .unwrap()
            .is_empty()
    );
    assert!(runtime.take_messages().is_empty(), "ack before durability");
    // A second transfer in the same poll must not replace the pending checkpoint.
    assert!(
        receiver
            .receive(3, &frames[0], &node, None)
            .unwrap()
            .is_none()
    );
    assert!(receiver.0.is_none());
    node.propose().unwrap();
    assert_eq!(
        node.partitions[&partition]
            .store()
            .unwrap()
            .state(AgentId(9))
            .unwrap(),
        state
    );
    assert!(!node.take_messages().is_empty());
    // A stale snapshot after sync cannot erase already installed rows either.
    let runtime = node.partitions.get_mut(&partition).unwrap();
    let empty = runtime.store().unwrap().stage().unwrap();
    runtime.receive_staged(snapshot(), empty).unwrap();
    node.propose().unwrap();
    drop(node);
    let journal = dir.path().join("journal");
    assert!(
        end(&journal) < CHUNK as u64,
        "the rows are in the store alone"
    );
    let node = open(dir.path());
    assert_eq!(
        node.partitions[&partition]
            .store()
            .unwrap()
            .state(AgentId(9))
            .unwrap(),
        state
    );
}

/// Where the journal's last frame ends, and its zeros begin.
fn end(journal: &std::path::Path) -> u64 {
    let bytes = std::fs::read(journal).unwrap();
    1 + bytes.iter().rposition(|&byte| byte != 0).unwrap() as u64
}

#[test]
fn an_earlier_sync_cannot_activate_or_acknowledge_a_staged_snapshot() {
    for finish_install in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut node = open(dir.path());
        node.partitions
            .get_mut(&Partition::ALL)
            .unwrap()
            .campaign()
            .unwrap();
        let mut vote = node.take_batch();
        assert!(!vote.is_empty());
        let journal = node.journal.as_mut().unwrap();
        writer::commit(&mut vote, journal).unwrap();

        // The transfer finishes before the event loop observes the vote's sync.
        let runtime = node.partitions.get_mut(&Partition::ALL).unwrap();
        let id = AgentId(1);
        let mut stage = runtime.store().unwrap().stage().unwrap();
        stage.insert(id, "key", "new").unwrap();
        runtime.receive_staged(snapshot(), stage).unwrap();
        node.persisted(vote).unwrap();
        let state = |node: &Node| {
            node.partitions[&Partition::ALL]
                .store()
                .unwrap()
                .state(id)
                .unwrap()
        };
        let acknowledged = |node: &mut Node| {
            node.take_messages().iter().any(|(_, request)| {
                matches!(request, Request::Raft(_, msg)
                    if msg.msg_type() == MessageType::MsgAppendResponse
                        && !msg.reject && msg.index == 31)
            })
        };
        assert!(state(&node).is_empty());
        assert!(!acknowledged(&mut node));
        if finish_install {
            node.propose().unwrap();
            assert_eq!(state(&node)["key"], "new");
            assert!(acknowledged(&mut node));
        }
        let expected = state(&node);
        drop(node);
        assert_eq!(state(&open(dir.path())), expected);
    }
}

#[test]
fn a_complete_base_selects_the_store_even_if_hard_state_is_torn() {
    for durable_base in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut node = open(dir.path());
        let runtime = node.partitions.get_mut(&Partition::ALL).unwrap();
        let mut stage = runtime.store().unwrap().stage().unwrap();
        stage.insert(AgentId(1), "key", "new").unwrap();
        runtime.receive_staged(snapshot(), stage).unwrap();
        let (writes, install) = runtime.take_writes();
        install.unwrap().prepare().unwrap();
        assert!(matches!(
            writes.as_slice(),
            [Write::Install(_), Write::State(_)]
        ));
        let wal = dir.path().join("journal");
        let before = end(&wal);
        let journal = node.journal.as_mut().unwrap();
        journal.write(0, writes).unwrap();
        journal.sync().unwrap();
        let after = end(&wal);
        drop(node);
        // Tear one shared append inside BASE or its following HardState.
        let cut = if durable_base { after - 1 } else { before + 1 };
        std::fs::OpenOptions::new()
            .write(true)
            .open(&wal)
            .unwrap()
            .set_len(cut)
            .unwrap();
        let node = open(dir.path());
        let runtime = &node.partitions[&Partition::ALL];
        let state = runtime.store().unwrap().state(AgentId(1)).unwrap();
        if durable_base {
            assert_eq!(state["key"], "new");
            assert_eq!(runtime.term(), 7);
        } else {
            assert!(state.is_empty());
        }
        drop(node);
        let node = open(dir.path());
        assert_eq!(
            node.partitions[&Partition::ALL]
                .store()
                .unwrap()
                .state(AgentId(1))
                .unwrap(),
            state
        );
    }
}

#[test]
fn reject_bad_lengths_identity_and_checksums_before_raft() {
    let dir = tempfile::tempdir().unwrap();
    let mut node = open(dir.path());
    let runtime = node.partitions.get_mut(&Partition::ALL).unwrap();
    let mut sender = sender(runtime.store_mut().unwrap());
    let mut receiver = Incoming::default();
    let first = sender.next().unwrap().0;
    assert!(
        receiver
            .receive(1, &first, &node, Some(Principal::Peer(3)))
            .is_err()
    );
    let mut invalid = first.clone();
    invalid[2..10].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(receiver.receive(1, &invalid, &node, None).is_err());
    assert!(receiver.0.is_none());
    receiver
        .receive(1, &first, &node, Some(Principal::Peer(1)))
        .unwrap();
    let (mut last, done) = sender.next().unwrap();
    assert!(done);
    *last.last_mut().unwrap() ^= 1;
    assert!(receiver.receive(1, &last, &node, None).is_err());
    assert!(receiver.0.is_none());
    assert_eq!(node.partitions[&Partition::ALL].term(), 0);
}

#[test]
fn check_split_headers_order_partition_utf8_and_agent_budget() {
    let dir = tempfile::tempdir().unwrap();
    let node = open(dir.path());
    let mut stage = node.partitions[&Partition::ALL]
        .store()
        .unwrap()
        .stage()
        .unwrap();
    let mut decoder = Decoder::default();
    let mut row = vec![0; 24];
    row[8] = 1;
    row.push(b'a');
    let mut append = |bytes: &[u8]| decoder.append(Partition::ALL, &mut stage, bytes);
    for byte in &row {
        append(&[*byte]).unwrap();
    }
    assert!(append(&row).is_err());
    let wrong = Partition {
        depth: 1,
        prefix: 1,
    };
    assert!(Decoder::default().append(wrong, &mut stage, &row).is_err());
    let mut full = Decoder {
        previous: Some(AgentId(0)),
        charge: MAX_STATE - 64,
        ..Decoder::default()
    };
    assert!(full.append(Partition::ALL, &mut stage, &row).is_err());
    row[24] = 255;
    assert!(
        Decoder::default()
            .append(Partition::ALL, &mut stage, &row)
            .is_err()
    );
    row[8..16].fill(255);
    assert!(
        Decoder::default()
            .append(Partition::ALL, &mut stage, &row)
            .is_err()
    );
}
