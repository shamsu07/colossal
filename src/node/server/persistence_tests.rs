//! Drive the TCP loop with the journal's writers deliberately held up.

mod overlap;

use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};

use colossal_log::history;
use raft::eraftpb::{ConfState, Entry, Message, Snapshot, SnapshotMetadata};

use super::*;
use crate::record::{RequestId, put_bytes, write_frame};
use crate::testing::COUNTER;
use crate::{AgentId, Cluster, Partition, Template, TenantId};

const LIMIT: Duration = Duration::from_secs(5);

fn stalled(run: impl FnOnce(&Writer, Sender<()>) -> Result<()>) {
    let (release, resume) = channel();
    let resume = Mutex::new(resume);
    Writer::run(
        |batch| {
            resume.lock().unwrap().recv_timeout(LIMIT).unwrap();
            writer::persist(batch)
        },
        |writer| run(writer, release),
    )
    .unwrap();
}

/// Waits for the batches the writer has.
fn finish(node: &mut Node, writer: &Writer) -> Result<Vec<Call>> {
    wait(node, writer, |node| node.syncing.is_empty())
}

/// Waits for a leader's store to be ready to take the live one's place.
fn prepare(node: &mut Node, writer: &Writer) -> Result<Vec<Call>> {
    wait(node, writer, |node| !node.prepared.is_empty())
}

fn wait(node: &mut Node, writer: &Writer, done: impl Fn(&Node) -> bool) -> Result<Vec<Call>> {
    let deadline = Instant::now() + LIMIT;
    let mut calls = Vec::new();
    while !done(node) {
        let left = deadline
            .checked_duration_since(Instant::now())
            .expect("writer stalled");
        let timeout = Timespec::try_from(left).unwrap();
        match event::poll(&mut writer.poll_fds(node.syncing.start), Some(&timeout)) {
            Ok(1..) => calls.extend(node.complete_sync(writer)?),
            Err(Errno::INTR) => {}
            other => panic!("missing journal wakeup: {other:?}"),
        }
    }
    Ok(calls)
}

fn send(id: u128) -> Request {
    Request::Send {
        request: RequestId(id),
        agent: AgentId(1),
        event: vec![1],
    }
}

/// Node 2 of a cluster whose other nodes don't run.
fn follower(dir: &Path) -> (Node, Cluster) {
    let cluster = Cluster {
        depth: 0,
        nodes: (1..=3).map(|id| (id, ([127, 0, 0, 1], 0).into())).collect(),
    };
    (Node::open(dir, 2, cluster.clone()).unwrap(), cluster)
}

/// From node 1, which leads in term 7.
fn append(index: u64, data: Vec<u8>) -> Message {
    let mut message = Message {
        from: 1,
        to: 2,
        term: 7,
        index: index - 1,
        log_term: if index == 1 { 0 } else { 7 },
        commit: index,
        entries: vec![Entry {
            index,
            term: 7,
            data,
            ..Entry::default()
        }],
        ..Message::default()
    };
    message.set_msg_type(MessageType::MsgAppend);
    message
}

/// The snapshot through entry `index`, from node 1.
fn install(index: u64) -> Message {
    let mut message = Message {
        from: 1,
        to: 2,
        term: 7,
        snapshot: Some(Snapshot {
            data: Vec::new(),
            metadata: Some(SnapshotMetadata {
                conf_state: Some(ConfState::from((vec![1, 2, 3], vec![]))),
                index,
                term: 7,
            }),
        }),
        ..Message::default()
    };
    message.set_msg_type(MessageType::MsgSnapshot);
    message
}

#[test]
#[expect(clippy::cognitive_complexity, reason = "step 3 replaces this")]
fn quorum_and_client_traffic_continue_during_a_stalled_sync() {
    let dir = tempfile::tempdir().unwrap();
    let mut nodes = crate::node::tests::elected_nodes(dir.path());
    let group = Partition::ALL;
    let id = nodes
        .values()
        .find(|n| n.serves(group).is_some())
        .unwrap()
        .id;
    let mut leader = nodes.remove(&id).unwrap();
    let term = leader.serves(group).unwrap();
    let mut server = Server::bind(id, &leader.cluster.nodes, None).unwrap();
    let mut socket = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
    stalled(|writer, release| {
        leader.receive(11, send(1))?;
        assert!(leader.start_sync(writer, &mut server)?.is_empty());
        assert_eq!(leader.syncing.len(), 1);
        let mut frame = Vec::new();
        put_bytes(&mut frame, &send(2).encode());
        socket.write_all(&frame)?;
        let deadline = Instant::now() + LIMIT;
        while leader.tokens < 2 {
            assert!(Instant::now() < deadline);
            server.wait(writer.poll_fds(0).into_iter(), deadline)?;
            server.receive(&mut leader)?;
        }
        assert_eq!(leader.held.len(), 2);
        assert_eq!(leader.take_jobs()?.len(), 1);
        // More than two election periods. Both followers actually persist
        // and acknowledge the entry before the leader's disk finishes.
        let mut acknowledgements = std::collections::BTreeSet::new();
        for _ in 0..25 {
            leader.tick()?;
            for (peer, request) in leader.take_messages() {
                let follower = nodes.get_mut(&peer).unwrap();
                follower.receive(0, request)?;
                follower.propose()?;
                for (to, reply) in follower.take_messages() {
                    if to == id {
                        if matches!(&reply, Request::Raft(_, m)
                            if m.msg_type() == MessageType::MsgAppendResponse && !m.reject)
                        {
                            acknowledgements.insert(peer);
                        }
                        leader.receive(0, reply)?;
                    }
                }
            }
            assert_eq!(leader.serves(group), Some(term));
            assert!(leader.complete_sync(writer)?.is_empty());
            assert!(leader.take_replies().is_empty());
        }
        assert_eq!(acknowledgements.len(), 2);
        release.send(()).unwrap();
        assert!(finish(&mut leader, writer)?.is_empty());
        assert_eq!(leader.take_replies(), [(11, Reply::Done)]);
        assert_eq!(leader.held.len(), 1);
        assert!(leader.complete_sync(writer)?.is_empty());
        assert!(leader.take_replies().is_empty());
        Ok(())
    });
}

#[test]
fn a_sync_error_stops_the_node_without_an_acknowledgement() {
    let dir = tempfile::tempdir().unwrap();
    let cluster = Cluster {
        depth: 1,
        nodes: BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]),
    };
    let mut node = Node::open(dir.path(), 1, cluster).unwrap();
    node.add(AgentId(1), TenantId(1), &Template::new(COUNTER))
        .unwrap();
    for runtime in node.partitions.values_mut() {
        runtime.campaign().unwrap();
    }
    node.propose().unwrap();
    let mut server = Server::bind(node.id, &node.cluster.nodes, None).unwrap();
    Writer::run(
        |_| Err(io::Error::other("injected sync failure").into()),
        |writer| {
            node.receive(1, send(1))?;
            assert!(node.start_sync(writer, &mut server)?.is_empty());
            assert!(
                finish(&mut node, writer)
                    .unwrap_err()
                    .to_string()
                    .contains("injected sync failure")
            );
            assert!(matches!(node.complete_sync(writer), Err(Error::Stopped)));
            assert!(matches!(node.propose(), Err(Error::Stopped)));
            assert!(node.take_replies().is_empty());
            assert!(node.take_messages().is_empty());
            assert!(node.partitions.keys().all(|&p| node.serves(p).is_none()));
            Ok(())
        },
    )
    .unwrap();
}

#[test]
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn one_backlogged_follower_does_not_block_another_on_the_same_socket() {
    let dir = tempfile::tempdir().unwrap();
    let cluster = Cluster {
        depth: 1,
        nodes: (1..=3).map(|id| (id, ([127, 0, 0, 1], 0).into())).collect(),
    };
    let mut node = Node::open(dir.path(), 2, cluster).unwrap();
    let mut server = Server::bind(2, &node.cluster.nodes, None).unwrap();
    let mut socket = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
    let groups: Vec<_> = Partition::all(1).collect();
    let append = |group, index| {
        let mut msg = Message {
            from: 1,
            to: 2,
            term: 1,
            index: index - 1,
            log_term: u64::from(index > 1),
            entries: vec![Entry {
                index,
                term: 1,
                ..Entry::default()
            }],
            ..Message::default()
        };
        msg.set_msg_type(MessageType::MsgAppend);
        Request::Raft(group, Box::new(msg))
    };
    stalled(|writer, release| {
        node.receive(0, append(groups[0], 1))?;
        node.start_sync(writer, &mut server)?;
        node.next_sync = Instant::now() + 2 * LIMIT;
        node.receive(0, append(groups[0], 2))?;
        server.read_ahead[0] = READ_AHEAD;
        let mut frames = Vec::new();
        put_bytes(&mut frames, &append(groups[0], 3).encode());
        put_bytes(&mut frames, &append(groups[1], 1).encode());
        socket.write_all(&frames)?;
        let deadline = Instant::now() + LIMIT;
        while !node.partitions[&groups[1]].queued_for_disk() {
            assert!(Instant::now() < deadline);
            server.wait(writer.poll_fds(0).into_iter(), deadline)?;
            server.receive(&mut node)?;
        }
        assert!(node.take_messages().is_empty());
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        let acks = |node: &mut Node| {
            node.take_messages()
                .into_iter()
                .map(|(_, request)| {
                    let Request::Raft(group, msg) = request else {
                        panic!()
                    };
                    assert_eq!(msg.msg_type(), MessageType::MsgAppendResponse);
                    assert!(!msg.reject);
                    (group, msg.index)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(acks(&mut node), [(groups[0], 1)]);
        node.start_sync(writer, &mut server)?;
        assert_eq!(server.read_ahead[0], 0);
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        assert_eq!(acks(&mut node), [(groups[0], 2), (groups[1], 1)]);
        Ok(())
    });
}

#[test]
fn a_follower_that_takes_no_more_entries_still_answers_heartbeats() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, cluster) = follower(dir.path());
    let mut server = Server::bind(2, &cluster.nodes, None).unwrap();
    let mut socket = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
    let request = |message| Request::Raft(Partition::ALL, Box::new(message));
    stalled(|writer, release| {
        node.receive(0, request(append(1, Vec::new())))?;
        node.start_sync(writer, &mut server)?;
        node.next_sync = Instant::now() + 2 * LIMIT;
        server.read_ahead[0] = READ_AHEAD;
        let mut heartbeat = Message {
            from: 1,
            to: 2,
            term: 7,
            ..Message::default()
        };
        heartbeat.set_msg_type(MessageType::MsgHeartbeat);
        write_frame(&mut socket, &request(heartbeat).encode())?;
        let deadline = Instant::now() + LIMIT;
        let answer = loop {
            assert!(Instant::now() < deadline);
            server.wait(writer.poll_fds(0).into_iter(), deadline)?;
            server.receive(&mut node)?;
            if let Some((1, Request::Raft(_, message))) = node.take_messages().pop() {
                break message.msg_type();
            }
        };
        assert_eq!(answer, MessageType::MsgHeartbeatResponse);
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        Ok(())
    });
}

#[test]
fn a_follower_takes_a_window_of_large_appends_during_a_sync() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, cluster) = follower(dir.path());
    let mut server = Server::bind(2, &cluster.nodes, None).unwrap();
    let mut socket = TcpStream::connect(server.listener.local_addr().unwrap()).unwrap();
    let request = |index, data| {
        let mut message = append(index, data);
        message.commit = 1;
        Request::Raft(Partition::ALL, Box::new(message))
    };
    stalled(|writer, release| {
        node.receive(0, request(1, Vec::new()))?;
        node.start_sync(writer, &mut server)?;
        node.next_sync = Instant::now() + 2 * LIMIT;
        let leader = std::thread::spawn(move || {
            for index in 2..=17 {
                let frame = request(index, vec![0; 1 << 20]).encode();
                write_frame(&mut socket, &frame).unwrap();
            }
            socket
        });
        let deadline = Instant::now() + LIMIT;
        while server.read_ahead[0] < 16 << 20 {
            assert!(Instant::now() < deadline);
            server.wait(writer.poll_fds(0).into_iter(), deadline)?;
            server.receive(&mut node)?;
        }
        leader.join().unwrap();
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        node.start_sync(writer, &mut server)?;
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        let acks = node.take_messages();
        let Some((1, Request::Raft(_, ack))) = acks.last() else {
            panic!("no answer")
        };
        assert_eq!((ack.index, ack.reject), (17, false));
        Ok(())
    });
}

#[test]
fn a_partition_goes_on_while_its_checkpoint_syncs() {
    let dir = tempfile::tempdir().unwrap();
    let crashed = tempfile::tempdir().unwrap();
    let (mut node, mut server) = alone(dir.path());
    let id = AgentId(1);
    let journal = dir.path().join("journal");
    let archived = |node: &Node| {
        let mut through = 0;
        let history = history(&journal, node.cluster.depth, 0, |entry| {
            through = entry.index;
            Ok::<_, Error>(())
        });
        assert_eq!(history.unwrap().gap, None);
        through
    };
    stalled(|writer, release| {
        node.runtime(id).send(id, &vec![0; 1 << 20])?;
        node.start_sync(writer, &mut server)?;
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        let mut checkpoint = node.runtime(id).take_checkpoint().expect("a full log");

        // Commits, steps and reads all go on, and the log stays as it was.
        node.receive(1, send(1))?;
        node.start_sync(writer, &mut server)?;
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        assert_eq!(node.take_replies(), [(1, Reply::Done)]);
        assert_eq!(node.take_jobs()?.len(), 1);
        node.runtime(id).state(id)?;
        assert_eq!(node.journal.as_ref().unwrap().store_range(0).0, 0);
        assert!(
            node.runtime(id).take_checkpoint().is_none(),
            "one at a time"
        );

        checkpoint.sync()?;
        node.runtime(id).checkpointed(checkpoint)?;
        node.start_sync(writer, &mut server)?;
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        let (covered, last) = node.journal.as_ref().unwrap().store_range(0);
        assert!(0 < covered && covered < last, "later entries stay");
        assert_eq!(archived(&node), last);

        // A crash leaves the files as they are now, and the log needs what it trimmed.
        for file in ["journal", "partition-0.store"] {
            std::fs::copy(dir.path().join(file), crashed.path().join(file))?;
        }
        Ok(())
    });
    Node::open(crashed.path(), 1, node.cluster.clone()).unwrap();
}

#[test]
fn a_checkpoint_keeps_the_snapshot_that_the_durable_log_starts_from() {
    let dir = tempfile::tempdir().unwrap();
    let crashed = tempfile::tempdir().unwrap();
    let (mut node, mut server) = alone(dir.path());
    let id = AgentId(1);
    stalled(|writer, release| {
        let mut commit = |node: &mut Node, len| {
            node.runtime(id).send(id, &vec![0; len])?;
            node.start_sync(writer, &mut server)?;
            release.send(()).unwrap();
            finish(node, writer)
        };
        commit(&mut node, 1 << 20)?;
        node.runtime(id).finish_checkpoint()?;
        commit(&mut node, 2 << 20)?;
        let mut second = node.runtime(id).take_checkpoint().expect("a full log");
        commit(&mut node, 4 << 20)?;
        let (covered, _) = node.journal.as_ref().unwrap().store_range(0);
        assert!(covered > 0);

        // The third is durable before the journal has recorded the second.
        second.sync()?;
        node.runtime(id).checkpointed(second)?;
        node.runtime(id).tick()?;
        let mut third = node.runtime(id).take_checkpoint().expect("a full log");
        third.sync()?;
        for file in ["journal", "partition-0.store"] {
            std::fs::copy(dir.path().join(file), crashed.path().join(file))?;
        }
        Ok(())
    });
    Node::open(crashed.path(), 1, node.cluster.clone()).unwrap();
}

#[test]
fn a_checkpoint_that_fails_stops_the_node() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, mut server) = alone(dir.path());
    // The archive can't be made where a file is in the way.
    std::fs::write(dir.path().join("journal.archive"), b"").unwrap();
    Writer::run(writer::persist, |writer| {
        work(&mut node);
        node.start_sync(writer, &mut server)?;
        finish(&mut node, writer)?;
        node.start_sync(writer, &mut server)?;
        let failed = wait(&mut node, writer, |_| false);
        assert!(matches!(failed, Err(Error::Io(_))));
        assert!(matches!(node.complete_sync(writer), Err(Error::Stopped)));
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_snapshot_ack_waits_for_the_store_and_a_later_append_waits_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, cluster) = follower(dir.path());
    let mut server = Server::bind(2, &cluster.nodes, None).unwrap();
    let group = Partition::ALL;
    let id = AgentId(1);
    let runtime = node.runtime(id);
    runtime.stream_snapshots();
    let mut stage = runtime.store().unwrap().stage().unwrap();
    stage.insert(id, "key", "new").unwrap();
    runtime.receive_staged(install(31), stage).unwrap();
    let ack = |node: &mut Node, index| {
        let replies = node.take_messages();
        assert!(matches!(replies.as_slice(), [(1, Request::Raft(_, m))]
            if m.msg_type() == MessageType::MsgAppendResponse && !m.reject && m.index == index));
    };
    stalled(|writer, release| {
        node.start_sync(writer, &mut server)?;
        assert!(node.runtime(id).store().is_none());
        let append = Request::Raft(group, Box::new(append(32, Vec::new())));
        node.receive(0, append)?;
        node.tick()?;
        assert!(node.take_messages().is_empty());
        prepare(&mut node, writer)?;
        assert!(node.runtime(id).store().is_none());
        node.start_sync(writer, &mut server)?;
        assert!(node.take_messages().is_empty());
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        assert_eq!(node.runtime(id).store().unwrap().state(id)?["key"], "new");
        ack(&mut node, 31);
        node.start_sync(writer, &mut server)?;
        assert!(node.take_messages().is_empty());
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        ack(&mut node, 32);
        Ok(())
    });
    drop(node);
    let mut reopened = Node::open(dir.path(), 2, cluster).unwrap();
    assert_eq!(
        reopened.runtime(id).store().unwrap().state(id).unwrap()["key"],
        "new"
    );
}

#[test]
fn a_leaders_snapshot_overtakes_a_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, cluster) = follower(dir.path());
    let id = AgentId(1);
    let mut large = crate::record::Batch::default();
    large.append_event(id, &crate::agent::Event::Message(vec![0; 1 << 20]));
    let append = append(1, large.into_bytes());
    node.runtime(id).receive(append).unwrap();
    let mut server = Server::bind(2, &cluster.nodes, None).unwrap();
    stalled(|writer, release| {
        node.start_sync(writer, &mut server)?;
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        let mut checkpoint = node.runtime(id).take_checkpoint().expect("a full log");

        let mut stage = node.runtime(id).store().unwrap().stage()?;
        stage.insert(id, "key", "new")?;
        node.runtime(id).receive_staged(install(31), stage)?;
        checkpoint.sync()?;
        node.runtime(id).checkpointed(checkpoint)?;
        node.start_sync(writer, &mut server)?;
        prepare(&mut node, writer)?;
        node.start_sync(writer, &mut server)?;
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        assert_eq!(node.runtime(id).store().unwrap().state(id)?["key"], "new");

        // The log goes on from the snapshot.
        node.runtime(id).receive(self::append(32, Vec::new()))?;
        node.start_sync(writer, &mut server)?;
        release.send(()).unwrap();
        finish(&mut node, writer)?;
        Ok(())
    });
    drop(node);
    let node = Node::open(dir.path(), 2, cluster).unwrap();
    assert_eq!(node.journal.as_ref().unwrap().store_range(0), (31, 32));
}

#[test]
fn server_exit_joins_the_writer_even_without_reading_its_completion() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let cluster = Cluster {
        depth: 0,
        nodes: BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]),
    };
    let mut node = Node::open(dir.path(), 1, cluster.clone()).unwrap();
    let mut server = Server::bind(1, &cluster.nodes, None).unwrap();
    node.runtime(AgentId(0)).campaign().unwrap();
    let synced = AtomicBool::new(false);
    let result = Writer::run(
        |batch| {
            writer::persist(batch)?;
            synced.store(true, Ordering::Release);
            Ok(())
        },
        |writer| {
            node.start_sync(writer, &mut server)?;
            Err::<(), _>(Error::Stopped)
        },
    );
    assert!(matches!(result, Err(Error::Stopped)));
    assert!(synced.load(Ordering::Acquire));
    drop(node);
    let mut reopened = Node::open(dir.path(), 1, cluster).unwrap();
    assert!(reopened.runtime(AgentId(0)).term() > 0);
}

/// A node that leads alone, with one agent.
fn alone(dir: &Path) -> (Node, Server) {
    let cluster = Cluster {
        depth: 0,
        nodes: BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]),
    };
    let mut node = Node::open(dir, 1, cluster).unwrap();
    let id = AgentId(1);
    node.add(id, TenantId(1), &Template::new(b"")).unwrap();
    node.runtime(id).campaign().unwrap();
    node.propose().unwrap();
    let server = Server::bind(1, &node.cluster.nodes, None).unwrap();
    (node, server)
}

/// A node with a journal long enough to need a next file.
fn busy(dir: &Path) -> (Node, Server) {
    let (mut node, server) = alone(dir);
    for _ in 0..5 {
        work(&mut node);
        node.propose().unwrap();
    }
    (node, server)
}

/// Has the agent take an event of 1 MiB.
fn work(node: &mut Node) {
    use crate::agent::Status;
    let id = AgentId(1);
    node.runtime(id).send(id, &vec![1; 1 << 20]).unwrap();
    for job in node.take_jobs().unwrap() {
        node.finish(job.answer(Status::Done, Vec::new()));
    }
}

#[test]
fn a_busy_journal_moves_to_the_next_file_beside_commits() {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("journal");
    let next = dir.path().join("journal.next");
    let (mut node, mut server) = busy(dir.path());
    assert!(!next.exists());
    Writer::run(writer::persist, |writer| {
        let deadline = Instant::now() + 6 * LIMIT;
        node.start_sync(writer, &mut server)?;
        // Commits go on while the zeros are written.
        node.receive(1, send(1))?;
        node.start_sync(writer, &mut server)?;
        finish(&mut node, writer)?;
        assert_eq!(node.take_replies(), [(1, Reply::Done)]);
        // The other thread may not have made the file yet.
        let written = next.metadata().map_or(0, |file| file.len());
        assert!(written < 32 << 20, "still being written");
        while node.next.is_none() {
            assert!(Instant::now() < deadline);
            server.wait(writer.poll_fds(node.syncing.start).into_iter(), deadline)?;
            node.complete_sync(writer)?;
        }
        let size = next.metadata()?.len();
        while next.exists() {
            assert!(Instant::now() < deadline);
            work(&mut node);
            node.start_sync(writer, &mut server)?;
            finish(&mut node, writer)?;
        }
        assert_eq!(journal.metadata()?.len(), size);
        Ok(())
    })
    .unwrap();
}

#[test]
fn an_exit_does_not_wait_for_the_rest_of_the_next_file() {
    let dir = tempfile::tempdir().unwrap();
    let next = dir.path().join("journal.next");
    let (mut node, mut server) = busy(dir.path());
    Writer::run(writer::persist, |writer| {
        node.start_sync(writer, &mut server)?;
        Ok(())
    })
    .unwrap();
    assert!(next.metadata().unwrap().len() < 1 << 20);
}

#[test]
fn a_next_file_that_cannot_be_written_stops_the_node() {
    let dir = tempfile::tempdir().unwrap();
    let (mut node, mut server) = busy(dir.path());
    std::fs::create_dir(dir.path().join("journal.next")).unwrap();
    Writer::run(writer::persist, |writer| {
        node.start_sync(writer, &mut server)?;
        assert!(matches!(
            wait(&mut node, writer, |node| node.next.is_some()),
            Err(Error::Io(_))
        ));
        assert!(matches!(node.propose(), Err(Error::Stopped)));
        Ok(())
    })
    .unwrap();
}
