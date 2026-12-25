//! Nodes replicating one partition in this process: elections, failover and catching up.

use colossal::Message;

use super::*;

/// Nodes 1 to 3, each with the counter as agent 1 and the tally as agent 2, and a network that
/// carries messages only when the test says so.
pub(super) struct Cluster {
    pub(super) dir: tempfile::TempDir,
    pub(super) templates: [Template; 2],
    pub(super) nodes: BTreeMap<u64, Runner>,
}

impl Cluster {
    pub(super) fn new() -> Self {
        let mut cluster = Self {
            dir: tempfile::tempdir().unwrap(),
            templates: [Template::new(COUNTER), Template::new(&tally())],
            nodes: BTreeMap::new(),
        };
        for id in 1..=3 {
            cluster.start(id);
        }
        cluster
    }

    /// Starts node `id`, or restarts it from its journal.
    pub(super) fn start(&mut self, id: u64) {
        self.nodes.remove(&id);
        let path = self.dir.path().join(format!("node{id}"));
        let mut node = Runtime::open(&path, Partition::ALL, id, &[1, 2, 3]).unwrap();
        for (id, template) in (1..).map(AgentId).zip(&self.templates) {
            node.add(id, TENANT, template).unwrap();
        }
        self.nodes.insert(id, Runner::new(node, WORKER));
    }

    pub(super) fn node(&mut self, id: u64) -> &mut Runner {
        self.nodes.get_mut(&id).unwrap()
    }

    /// Delivers one round of messages over the links `link` allows, losing the rest. Returns
    /// whether any were sent.
    pub(super) fn round(&mut self, link: impl Fn(u64, u64) -> bool) -> bool {
        let sent: Vec<Message> = self
            .nodes
            .values_mut()
            .flat_map(|node| node.take_messages())
            .collect();
        let any = !sent.is_empty();
        for message in sent {
            if link(message.from, message.to)
                && let Some(node) = self.nodes.get_mut(&message.to)
            {
                node.receive(message).unwrap();
            }
        }
        any
    }

    pub(super) fn settle(&mut self, link: impl Fn(u64, u64) -> bool) {
        while self.round(&link) {}
    }
}

pub(super) fn all(_: u64, _: u64) -> bool {
    true
}

#[test]
fn killing_the_leader_mid_invocation_loses_nothing() {
    let mut cluster = Cluster::new();
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);
    cluster.node(1).send(AgentId(1), b"increment").unwrap();
    assert!(
        cluster.node(1).run().unwrap().is_empty(),
        "the call waits until its step is committed"
    );

    // Only node 2 gets the step, which commits it. Node 1 releases the call, then dies before
    // telling anyone the step committed.
    cluster.round(|from, to| (from, to) == (1, 2));
    cluster.round(|from, to| (from, to) == (2, 1));
    let calls = cluster.node(1).run().unwrap();
    assert_eq!(calls.len(), 1);
    cluster.nodes.remove(&1);

    // Node 3 lacks the step, so it cannot win. Node 2 wins and releases the same call.
    cluster.node(3).campaign().unwrap();
    cluster.settle(all);
    assert!(!cluster.node(3).is_serving());
    cluster.node(2).campaign().unwrap();
    cluster.settle(all);
    assert_eq!(cluster.node(2).run().unwrap(), calls);

    cluster.start(1);
    cluster.node(2).tick().unwrap();
    cluster.node(2).resume(&calls[0], b"1").unwrap();
    cluster.node(2).run().unwrap();
    cluster.settle(all);
    for id in 1..=3 {
        assert_eq!(
            count(cluster.node(id), AgentId(1)),
            Some("1".into()),
            "node {id}"
        );
    }
}

#[test]
fn a_receipt_waits_for_commit_and_is_unknown_once_the_lead_is_lost() {
    let mut cluster = Cluster::new();
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);

    cluster.node(1).send(AgentId(2), b"kept").unwrap();
    cluster.node(1).receipt(1);
    cluster.node(1).run().unwrap();
    assert_eq!(cluster.node(1).take_receipts(), []);
    cluster.settle(all);
    cluster.node(1).receipt(2);
    cluster.node(1).tick().unwrap();
    let committed = [Receipt::Committed(1), Receipt::Committed(2)];
    assert_eq!(cluster.node(1).take_receipts(), committed);

    // Cut off, node 1 takes input that never commits, and node 2 takes over.
    let apart = |from, to| from != 1 && to != 1;
    cluster.node(1).send(AgentId(2), b"lost").unwrap();
    cluster.node(1).receipt(3);
    cluster.node(1).run().unwrap();
    cluster.node(2).campaign().unwrap();
    cluster.settle(apart);
    cluster.node(2).tick().unwrap();
    cluster.settle(all);
    assert_eq!(cluster.node(1).take_receipts(), [Receipt::Unknown(3)]);
    cluster.node(1).receipt(4);
    assert_eq!(cluster.node(1).take_receipts(), [Receipt::Unknown(4)]);
}

#[test]
fn a_leader_deposed_and_reelected_still_runs_the_input_it_took() {
    let mut cluster = Cluster::new();
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);
    cluster
        .node(1)
        .send_once(RequestId(1), AgentId(1), b"increment")
        .unwrap();
    cluster
        .node(1)
        .send_once(RequestId(2), AgentId(1), b"increment")
        .unwrap();
    cluster.node(1).run().unwrap();
    cluster.settle(all);

    // Losing the lead, node 1 applies its log again from the start.
    cluster.node(2).campaign().unwrap();
    cluster.settle(all);
    cluster.node(1).campaign().unwrap();
    for _ in 0..5 {
        cluster.settle(all);
        for call in cluster.node(1).run().unwrap() {
            cluster.node(1).resume(&call, b"1").unwrap();
        }
    }
    cluster.settle(all);
    for id in 1..=3 {
        assert_eq!(
            count(cluster.node(id), AgentId(1)),
            Some("2".into()),
            "node {id}"
        );
    }
}

#[test]
fn a_leader_cut_off_from_its_majority_steps_down() {
    let mut cluster = Cluster::new();
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);

    let apart = |from, to| from != 1 && to != 1;
    cluster.node(1).send(AgentId(2), b"stranded").unwrap();
    cluster.node(1).receipt(1);
    cluster.node(1).run().unwrap();
    for _ in 0..20 {
        cluster.node(1).tick().unwrap();
        cluster.settle(apart);
    }
    assert!(!cluster.node(1).is_serving(), "check-quorum");
    assert_eq!(cluster.node(1).take_receipts(), [Receipt::Unknown(1)]);
}

#[test]
fn a_node_cut_off_rejoins_without_deposing_the_leader() {
    let mut cluster = Cluster::new();
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);

    // Alone, node 3 times out again and again, but can't win a pre-vote.
    let alone = |from, to| from != 3 && to != 3;
    for _ in 0..50 {
        for id in 1..=3 {
            cluster.node(id).tick().unwrap();
        }
        cluster.settle(alone);
    }
    cluster.node(1).tick().unwrap();
    cluster.settle(all);
    assert!(cluster.node(1).is_serving(), "pre-vote");
    assert_eq!(cluster.node(3).leader(), Some(1));
}

#[test]
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn a_node_cut_off_catches_up_from_its_leaders_snapshot() {
    let mut cluster = Cluster::new();
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);

    // Node 3 misses more than node 1's log keeps, starting with a tally that nothing writes again.
    let apart = |from, to| from != 3 && to != 3;
    cluster.node(1).send(AgentId(2), b"tally").unwrap();
    cluster.node(1).run().unwrap();
    let event = vec![b'x'; 8 << 10];
    for _ in 0..32 {
        cluster.node(1).send(AgentId(1), &event).unwrap();
        cluster.node(1).run().unwrap();
        cluster.settle(apart);
        let calls = cluster.node(1).run().unwrap();
        cluster.node(1).resume(&calls[0], b"1").unwrap();
        cluster.node(1).run().unwrap();
        cluster.settle(apart);
    }
    assert!(
        trimmed(&cluster.dir.path().join("node1")),
        "never snapshotted"
    );

    // The first snapshot node 1 sends is lost on the way, so it has to send another.
    cluster.node(1).tick().unwrap();
    let mut lost = false;
    loop {
        let sent: Vec<Message> = (1..=3)
            .flat_map(|id| cluster.node(id).take_messages())
            .collect();
        if sent.is_empty() {
            break;
        }
        for message in sent {
            if message.snapshot.is_some() && !lost {
                lost = true;
            } else {
                cluster.node(message.to).receive(message).unwrap();
            }
        }
    }
    assert!(lost);
    cluster.node(1).tick().unwrap();
    cluster.settle(all);
    assert_eq!(count(cluster.node(3), AgentId(1)), Some("32".into()));
    assert_eq!(cluster.node(3).state(AgentId(2)).unwrap()["tally"], "x");

    // Node 3 restarts from the snapshot it was sent, and leads.
    cluster.start(3);
    cluster.node(3).campaign().unwrap();
    cluster.settle(all);
    cluster.node(3).send(AgentId(1), b"increment").unwrap();
    cluster.node(3).run().unwrap();
    cluster.settle(all);
    let calls = cluster.node(3).run().unwrap();
    cluster.node(3).resume(&calls[0], b"1").unwrap();
    cluster.node(3).run().unwrap();
    cluster.settle(all);
    for id in 1..=3 {
        assert_eq!(
            count(cluster.node(id), AgentId(1)),
            Some("33".into()),
            "node {id}"
        );
        assert_eq!(cluster.node(id).state(AgentId(2)).unwrap()["tally"], "x");
    }

    // Node 1 holds the whole history, and node 3 lacks what the snapshot covered.
    let agents = [
        (AgentId(1), TENANT, cluster.templates[0].clone()),
        (AgentId(2), TENANT, cluster.templates[1].clone()),
    ];
    let mut workers = Workers::new(Path::new(WORKER));
    let mut replay = |id| {
        replay(
            &cluster.dir.path().join(format!("node{id}")),
            Partition::ALL,
            &agents,
            &mut workers,
        )
    };
    let whole = replay(1).unwrap();
    assert_eq!(
        (whole.steps, whole.diverged.len(), whole.gap),
        (67, 0, None)
    );
    assert_eq!(replay(3).unwrap().gap, Some(1));
}

#[test]
fn a_leader_snapshots_only_what_it_has_proposed() {
    let mut cluster = Cluster::new();
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);

    // The first entry has node 1 snapshot, and the second has it want to again once that
    // snapshot is saved, while it holds input it hasn't proposed.
    cluster
        .node(1)
        .send(AgentId(1), &vec![b'x'; 128 << 10])
        .unwrap();
    cluster.node(1).propose().unwrap();
    cluster
        .node(1)
        .send(AgentId(1), &vec![b'x'; 256 << 10])
        .unwrap();
    cluster.node(1).propose().unwrap();
    cluster.node(1).send(AgentId(1), b"unproposed").unwrap();
    cluster.settle(all);
    cluster.node(1).propose().unwrap();
    cluster.settle(all);

    // After a restart, node 1 runs each of the three events once.
    cluster.start(1);
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);
    loop {
        cluster.node(1).run().unwrap();
        cluster.settle(all);
        let calls = cluster.node(1).run().unwrap();
        let Some(call) = calls.first() else {
            break;
        };
        cluster.node(1).resume(call, b"1").unwrap();
    }
    assert_eq!(count(cluster.node(1), AgentId(1)), Some("3".into()));
}

#[test]
fn a_deposed_leader_forgets_what_it_ran_alone() {
    let mut cluster = Cluster::new();
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);

    // Node 1 runs an increment and a tally while partitioned; node 2 takes over and runs its own
    // increment.
    let apart = |from, to| from != 1 && to != 1;
    cluster.node(1).send(AgentId(1), b"increment").unwrap();
    cluster.node(1).send(AgentId(2), b"tally").unwrap();
    cluster.node(1).run().unwrap();
    cluster.node(2).campaign().unwrap();
    cluster.settle(apart);
    cluster.node(2).send(AgentId(1), b"increment").unwrap();
    cluster.node(2).run().unwrap();
    cluster.settle(apart);
    let calls = cluster.node(2).run().unwrap();
    cluster.node(2).resume(&calls[0], b"1").unwrap();
    cluster.node(2).run().unwrap();

    // The partition heals: node 1 must drop its increment, even after leading again.
    cluster.node(2).tick().unwrap();
    cluster.settle(all);
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);
    assert!(cluster.node(1).run().unwrap().is_empty());
    cluster.settle(all);
    assert!(cluster.node(1).run().unwrap().is_empty());
    for id in 1..=3 {
        assert_eq!(
            count(cluster.node(id), AgentId(1)),
            Some("1".into()),
            "node {id}"
        );
        let tally = cluster.node(id).state(AgentId(2)).unwrap();
        assert!(tally.is_empty(), "node {id}");
    }
}

#[test]
fn a_step_out_when_the_lead_is_lost_runs_again_and_counts_once() {
    let mut cluster = Cluster::new();
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);
    cluster.node(1).send(AgentId(1), b"increment").unwrap();
    cluster.node(1).propose().unwrap();
    cluster.settle(all);
    let stale = cluster.node(1).take_jobs().unwrap();
    assert_eq!(stale.len(), 1);
    assert!(
        cluster.node(1).take_jobs().unwrap().is_empty(),
        "one step out per agent"
    );

    // Node 1 loses the lead and wins it back while the step is out, so it starts it again.
    cluster.node(2).campaign().unwrap();
    cluster.settle(all);
    cluster.node(1).campaign().unwrap();
    cluster.settle(all);
    let fresh = cluster.node(1).take_jobs().unwrap();
    assert_eq!(fresh.len(), 1);
    let node = cluster.node(1);
    let jobs = stale.into_iter().chain(fresh);
    let answers: Vec<_> = jobs.map(|job| node.workers.run(job).unwrap()).collect();
    for answer in answers {
        node.finish(answer);
    }
    node.propose().unwrap();
    cluster.settle(all);
    let calls = cluster.node(1).run().unwrap();
    assert_eq!(calls.len(), 1);
    cluster.node(1).resume(&calls[0], b"1").unwrap();
    cluster.node(1).run().unwrap();
    cluster.settle(all);
    for id in 1..=3 {
        assert_eq!(
            count(cluster.node(id), AgentId(1)),
            Some("1".into()),
            "node {id}"
        );
    }
}
