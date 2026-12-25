use colossal_log::history;
use raft::eraftpb::{Message, MessageType};

use super::replies::MAX_READ_BYTES;
use super::*;
use crate::agent::Status;
use crate::record::RequestId;
use crate::testing::COUNTER;

fn cluster(depth: u8, members: &[u64]) -> Cluster {
    Cluster {
        nodes: members
            .iter()
            .map(|id| (*id, "127.0.0.1:0".parse().unwrap()))
            .collect(),
        depth,
    }
}

#[test]
fn collecting_peer_messages_cannot_reset_the_state_reply_budget() {
    let dir = tempfile::tempdir().unwrap();
    let mut node = Node::open(dir.path(), 1, cluster(0, &[1])).unwrap();
    node.add(AgentId(1), TenantId(1), &Template::new(COUNTER))
        .unwrap();
    for _ in 0..40 {
        node.tick().unwrap();
        node.propose().unwrap();
    }
    node.read_bytes = MAX_READ_BYTES;
    node.receive(1, Request::State(AgentId(1))).unwrap();
    node.propose().unwrap();
    node.take_messages();
    assert_eq!(node.read_bytes, MAX_READ_BYTES);
    assert_eq!(node.take_replies(), [(1, Reply::Busy)]);
    node.receive(2, Request::State(AgentId(1))).unwrap();
    node.propose().unwrap();
    assert_eq!(node.take_replies(), [(2, Reply::State(State::new()))]);
}

#[test]
fn excessive_depth_never_creates_a_log() {
    let dir = tempfile::tempdir().unwrap();
    assert!(Node::open(dir.path(), 1, cluster(MAX_DEPTH + 1, &[1])).is_err());
    assert!(!dir.path().join("journal").exists());
}

#[test]
fn a_lone_input_excludes_old_receipts_grants_and_multiple_senders() {
    let dir = tempfile::tempdir().unwrap();
    let mut node = Node::open(dir.path(), 1, cluster(0, &[1])).unwrap();
    let id = AgentId(1);
    node.add(id, TenantId(1), &Template::new(COUNTER)).unwrap();
    node.runtime(id).campaign().unwrap();
    node.propose().unwrap();
    node.receive(
        1,
        Request::Grant {
            holder: id,
            target: id,
        },
    )
    .unwrap();
    assert_eq!(node.held.len(), 1);
    assert_eq!(node.lone_input_since(0), None);
    node.propose().unwrap();
    node.take_replies();
    let previous = node.tokens;
    let send = |request| Request::Send {
        agent: id,
        request: RequestId(request),
        event: vec![7],
    };
    node.receive(1, send(1)).unwrap();
    assert_eq!(node.lone_input_since(previous), Some(id));
    assert_eq!(node.lone_input_since(node.tokens), None);
    node.receive(2, send(2)).unwrap();
    assert_eq!(node.lone_input_since(previous), None);
}

#[test]
fn duplicate_retries_cannot_grow_the_receipt_queue_without_bound() {
    let dir = tempfile::tempdir().unwrap();
    let mut node = Node::open(dir.path(), 1, cluster(0, &[1])).unwrap();
    node.add(AgentId(1), TenantId(1), &Template::new(COUNTER))
        .unwrap();
    for _ in 0..40 {
        node.tick().unwrap();
        node.propose().unwrap();
    }
    for _ in 0..=MAX_RECEIPTS {
        node.receive(
            1,
            Request::Send {
                request: RequestId(1),
                agent: AgentId(1),
                event: Vec::new(),
            },
        )
        .unwrap();
    }
    assert_eq!(node.held.len(), MAX_RECEIPTS);
    assert_eq!(node.take_replies(), [(1, Reply::Busy)]);
    node.propose().unwrap();
    assert_eq!(node.take_replies().len(), MAX_RECEIPTS);
    assert!(node.held.is_empty());
}

#[test]
fn a_journal_belongs_to_one_node_and_topology() {
    let dir = tempfile::tempdir().unwrap();
    let open = |id, depth, members: &[u64]| Node::open(dir.path(), id, cluster(depth, members));
    let members = &[1, 2, 3];
    drop(open(1, 0, members).unwrap());
    assert!(open(2, 0, members).is_err());
    assert!(open(1, 1, members).is_err());
    assert!(open(1, 0, &[1, 2]).is_err());
    open(1, 0, members).unwrap();
}

#[test]
fn legacy_or_missing_node_logs_cannot_start_a_new_history() {
    let dir = tempfile::tempdir().unwrap();
    for file in ["partition-0", "partition-0.store"] {
        let path = dir.path().join(file);
        fs::create_dir(&path).unwrap();
        fs::write(path.join(file), b"legacy").unwrap();
        assert!(Node::open(&path, 1, cluster(0, &[1])).is_err());
        assert!(!path.join("journal").exists());
    }
}

fn open_nodes(path: &Path, depth: u8) -> BTreeMap<u64, Node> {
    let open = |id: u64| {
        let dir = path.join(id.to_string());
        let mut node = Node::open(&dir, id, cluster(depth, &[1, 2, 3])).unwrap();
        node.add(AgentId(1), TenantId(1), &Template::new(COUNTER))
            .unwrap();
        (id, node)
    };
    (1..=3).map(open).collect()
}

/// Ticks every node, then delivers what they send, except what `lose` takes.
pub(super) fn tick(nodes: &mut BTreeMap<u64, Node>, mut lose: impl FnMut(&Message) -> bool) {
    let mut sent = Vec::new();
    for node in nodes.values_mut() {
        node.tick().unwrap();
        node.propose().unwrap();
        sent.extend(node.take_messages());
    }
    for (to, request) in sent {
        let is_lost = matches!(&request, Request::Raft(_, message) if lose(message));
        if !is_lost && let Some(node) = nodes.get_mut(&to) {
            node.receive(0, request).unwrap();
        }
    }
}

pub(super) fn elected_nodes(path: &Path) -> BTreeMap<u64, Node> {
    let mut nodes = open_nodes(path, 0);
    for _ in 0..60 {
        tick(&mut nodes, |_| false);
    }
    nodes
}

/// The nodes that serve partitions of depth 2, in the partitions' order.
fn leaders(nodes: &BTreeMap<u64, Node>) -> Vec<Option<u64>> {
    let serving = |partition| nodes.values().find(|it| it.serves(partition).is_some());
    let partitions = Partition::all(2);
    partitions.map(|it| Some(serving(it)?.id)).collect()
}

#[test]
fn leaders_spread_out_again_once_a_node_is_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut nodes = open_nodes(dir.path(), 2);
    let spread = [1, 2, 3, 1].map(Some);
    for _ in 0..2 * BALANCE {
        tick(&mut nodes, |_| false);
    }
    assert_eq!(leaders(&nodes), spread);

    let away = nodes.remove(&1).unwrap();
    for _ in 0..2 * BALANCE {
        tick(&mut nodes, |_| false);
    }
    let without = leaders(&nodes);
    assert_eq!(without[1..3], spread[1..3]);
    assert!(without.iter().all(Option::is_some));

    nodes.insert(1, away);
    for _ in 0..2 * BALANCE {
        tick(&mut nodes, |_| false);
    }
    assert_eq!(leaders(&nodes), spread);
}

fn send(request: u128) -> Request {
    Request::Send {
        request: RequestId(request),
        agent: AgentId(1),
        event: vec![],
    }
}

/// Three nodes with one partition, which prefers node 1 and which node 2 leads.
fn led_by_another(path: &Path) -> BTreeMap<u64, Node> {
    let mut nodes = open_nodes(path, 0);
    let runtime = nodes.get_mut(&2).unwrap().runtime(AgentId(1));
    runtime.campaign().unwrap();
    for _ in 0..5 {
        tick(&mut nodes, |_| false);
    }
    assert!(nodes[&2].serves(Partition::ALL).is_some());
    nodes
}

#[test]
fn a_leader_goes_on_while_the_preferred_node_is_down_or_behind() {
    let dir = tempfile::tempdir().unwrap();
    let mut nodes = led_by_another(dir.path());
    let term = nodes[&2].serves(Partition::ALL);
    // Down, node 1 lacks nothing, since nothing is logged.
    for _ in 0..BALANCE + RESEND {
        tick(&mut nodes, |message| {
            assert_ne!(message.msg_type(), MessageType::MsgTimeoutNow);
            message.from == 1 || message.to == 1
        });
    }
    // Behind, it answers heartbeats. Were the lead on its way, input would wait.
    for input in 0..BALANCE / 2 {
        let leader = nodes.get_mut(&2).unwrap();
        leader.receive(1, send(input.into())).unwrap();
        for _ in 0..2 {
            tick(&mut nodes, |message| {
                message.to == 1 && message.msg_type() == MessageType::MsgAppend
            });
        }
        let replies = nodes.get_mut(&2).unwrap().take_replies();
        assert_eq!(replies, [(1, Reply::Done)], "input {input}");
    }
    assert_eq!(nodes[&2].serves(Partition::ALL), term);
}

#[test]
fn input_offered_while_the_lead_moves_is_taken_once() {
    for completes in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut nodes = led_by_another(dir.path());
        let mut order = None;
        for _ in 0..=BALANCE {
            tick(&mut nodes, |message| {
                let is_order = message.msg_type() == MessageType::MsgTimeoutNow;
                if is_order {
                    order = Some(message.clone());
                }
                is_order
            });
            if order.is_some() {
                break;
            }
        }
        let order = order.expect("node 2 hands over");

        let old = nodes.get_mut(&2).unwrap();
        old.receive(1, send(1)).unwrap();
        old.propose().unwrap();
        assert_eq!(old.take_replies(), []);
        if completes {
            let order = Request::Raft(Partition::ALL, Box::new(order));
            nodes.get_mut(&1).unwrap().receive(0, order).unwrap();
        }
        for _ in 0..20 {
            tick(&mut nodes, |_| false);
        }
        let mut replies = nodes.get_mut(&2).unwrap().take_replies();
        if completes {
            assert_eq!(replies, [(1, Reply::Unknown)]);
            let new = nodes.get_mut(&1).unwrap();
            new.receive(1, send(1)).unwrap();
            tick(&mut nodes, |_| false);
            tick(&mut nodes, |_| false);
            replies = nodes.get_mut(&1).unwrap().take_replies();
        }
        assert_eq!(replies, [(1, Reply::Done)]);

        let leader = nodes.get_mut(if completes { &1 } else { &2 }).unwrap();
        for jobs in [1, 0] {
            let started = leader.take_jobs().unwrap();
            assert_eq!(started.len(), jobs);
            for job in started {
                leader.finish(job.answer(Status::Done, vec![]));
            }
        }
    }
}

#[test]
fn only_durable_receipts_can_leave_before_the_next_sync() {
    let dir = tempfile::tempdir().unwrap();
    let mut nodes = elected_nodes(dir.path());
    let id = nodes
        .values()
        .find(|n| n.serves(Partition::ALL).is_some())
        .unwrap()
        .id;
    let mut leader = nodes.remove(&id).unwrap();
    let send = |id| Request::Send {
        request: RequestId(id),
        agent: AgentId(1),
        event: vec![],
    };
    leader.receive(1, send(1)).unwrap();
    leader.propose().unwrap();
    leader.collect_receipts();
    assert!(
        leader.replies.is_empty(),
        "local sync alone is insufficient"
    );

    let (peer, append) = leader.take_messages().into_iter().find(|(_, request)| {
        matches!(request, Request::Raft(_, message) if !message.entries.is_empty())
    }).unwrap();
    let follower = nodes.get_mut(&peer).unwrap();
    follower.receive(0, append).unwrap();
    follower.propose().unwrap();
    for (to, reply) in follower.take_messages() {
        if to == id {
            leader.receive(0, reply).unwrap();
        }
    }

    leader.receive(2, send(2)).unwrap();
    leader.collect_receipts();
    assert_eq!(mem::take(&mut leader.replies), [(1, Reply::Done)]);
    assert_eq!(leader.held.len(), 1);
    leader.journal.as_mut().unwrap().fail_next_write();
    assert!(leader.propose().is_err());
    assert!(leader.take_replies().is_empty());
}

#[test]
fn a_leader_can_replicate_before_sync_but_cannot_ack_a_failed_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut nodes = elected_nodes(dir.path());
    let leader = nodes
        .values_mut()
        .find(|node| node.serves(Partition::ALL).is_some())
        .unwrap();
    leader
        .receive(
            1,
            Request::Send {
                request: RequestId(1),
                agent: AgentId(1),
                event: b"new".to_vec(),
            },
        )
        .unwrap();
    leader.journal.as_mut().unwrap().fail_next_write();
    let mut early = Vec::new();
    let result = leader.propose_with(|_, request| {
        let Request::Raft(_, message) = request else {
            panic!("only raft can be sent early")
        };
        assert_eq!(message.msg_type(), raft::eraftpb::MessageType::MsgAppend);
        early.push(message.entries.len());
        true
    });
    assert!(result.is_err());
    assert!(early.iter().sum::<usize>() > 0);
    assert!(leader.take_replies().is_empty());
    assert!(matches!(leader.propose(), Err(Error::Stopped)));
}

#[test]
fn a_failed_write_stops_every_partition() {
    let dir = tempfile::tempdir().unwrap();
    let mut node = Node::open(dir.path(), 1, cluster(1, &[1])).unwrap();
    node.journal.as_mut().unwrap().fail_next_write();
    for _ in 0..40 {
        node.tick().unwrap();
        if node.propose().is_err() {
            break;
        }
    }
    assert!(matches!(node.propose(), Err(Error::Stopped)));
    assert!(matches!(node.tick(), Err(Error::Stopped)));
    assert!(matches!(node.state(AgentId(1)), Err(Error::Stopped)));
    assert!(node.take_messages().is_empty());
    assert!(node.take_replies().is_empty());
}

#[test]
fn a_compaction_waits_for_the_archive() {
    let dir = tempfile::tempdir().unwrap();
    let mut node = Node::open(dir.path(), 1, cluster(0, &[1])).unwrap();
    let id = AgentId(1);
    node.add(id, TenantId(1), &Template::new(COUNTER)).unwrap();
    node.runtime(id).campaign().unwrap();
    node.propose().unwrap();
    // The archive can't be made where a file is in the way.
    let archive = dir.path().join("journal.archive");
    std::fs::write(&archive, b"").unwrap();
    node.runtime(id).send(id, &vec![0; 1 << 20]).unwrap();
    assert!(matches!(node.propose(), Err(Error::Io(_))));
    assert!(matches!(node.propose(), Err(Error::Stopped)));
    drop(node);

    std::fs::remove_file(&archive).unwrap();
    drop(Node::open(dir.path(), 1, cluster(0, &[1])).unwrap());
    let mut events = 0;
    let history = history(&dir.path().join("journal"), 0, 0, |entry| {
        events += usize::from(entry.data.len() > 1 << 20);
        Ok::<_, Error>(())
    });
    assert_eq!(history.unwrap().gap, None);
    assert_eq!(events, 1);
}

#[test]
fn partitions_share_the_bound_on_history_equally() {
    let id = AgentId(1);
    let prefix = Partition::of(id, 1).prefix;
    // Each needs 64 MiB for the segment it writes. The rest of its share is for older ones.
    for (bound, kept) in [(128 << 20, 1), (132 << 20, 2)] {
        let dir = tempfile::tempdir().unwrap();
        for event in [1 << 20, 3 << 20] {
            let mut node = Node::open(dir.path(), 1, cluster(1, &[1])).unwrap();
            node.add(id, TenantId(1), &Template::new(COUNTER)).unwrap();
            node.runtime(id).campaign().unwrap();
            node.propose().unwrap();
            node.runtime(id).send(id, &vec![0; event]).unwrap();
            node.prepare_batch(|_, _| false).unwrap();
            let mut batch = node.take_batch();
            writer::commit(&mut batch, node.journal.as_mut().unwrap()).unwrap();
            node.persisted(batch).unwrap();
            // A checkpoint has the archive by now.
            node.keep_history(bound);
            node.propose().unwrap();
        }
        let archive = dir.path().join(format!("journal.archive/{prefix}"));
        assert_eq!(std::fs::read_dir(archive).unwrap().count(), kept);
    }
}

#[test]
fn limited_dispatch_rotates_between_busy_partitions() {
    let dir = tempfile::tempdir().unwrap();
    let mut node = Node::open(dir.path(), 1, cluster(1, &[1])).unwrap();
    let template = Template::new(COUNTER);
    for _ in 0..40 {
        node.tick().unwrap();
        node.propose().unwrap();
    }
    for partition in Partition::all(1) {
        for agent in (1..).map(AgentId).filter(|id| partition.holds(*id)).take(2) {
            node.add(agent, TenantId(1), &template).unwrap();
            node.receive(
                1,
                Request::Send {
                    request: RequestId(agent.0.into()),
                    agent,
                    event: Vec::new(),
                },
            )
            .unwrap();
        }
    }
    node.propose().unwrap();
    let mut full = Room::new(1, 0);
    full.take(TenantId(1));
    assert!(node.take_within(full).unwrap().is_empty());
    for partition in Partition::all(1).chain(Partition::all(1)) {
        let jobs = node.take_within(Room::new(1, 0)).unwrap();
        assert_eq!(jobs.len(), 1);
        assert!(partition.holds(jobs[0].agent));
    }
    assert!(node.take_jobs().unwrap().is_empty());
}

#[test]
fn a_tenant_busy_in_every_partition_holds_up_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let mut node = Node::open(dir.path(), 1, cluster(1, &[1])).unwrap();
    for _ in 0..40 {
        node.tick().unwrap();
        node.propose().unwrap();
    }
    let template = Template::new(COUNTER);
    let [busy, other] = [1, 2].map(TenantId);
    for partition in Partition::all(1) {
        let mut agents = (1..).map(AgentId).filter(|id| partition.holds(*id));
        for tenant in [busy, busy, other] {
            let agent = agents.next().unwrap();
            node.add(agent, tenant, &template).unwrap();
            node.runtime(agent).send(agent, b"").unwrap();
        }
    }
    let mut room = Room::new(1, 0);
    room.take(busy);
    let jobs = node.take_within(room).unwrap();
    let tenants: Vec<_> = jobs.iter().map(|job| job.tenant).collect();
    assert_eq!(tenants, [other]);
}
