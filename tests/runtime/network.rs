//! Three node processes on localhost, carrying Raft messages and mail over TCP.

use std::net::TcpListener;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use colossal::{Client, Cluster, Node, Reply, Request};
use raft::eraftpb::MessageType;

use super::*;

const NODE: &str = env!("CARGO_BIN_EXE_colossal");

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

/// Node processes 1 to 3, killed when dropped.
struct Nodes {
    dir: tempfile::TempDir,
    cluster: Cluster,
    /// `colossal node`'s arguments after the node's id.
    args: Vec<String>,
    running: BTreeMap<u64, Child>,
}

impl Nodes {
    /// Starts a cluster whose partitions have depth `depth`.
    fn start(depth: u8, agents: &[(AgentId, &[u8])]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        // Ports the system chose a moment ago, which nothing else on localhost should take first.
        let listeners: Vec<_> = (0..3)
            .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
            .collect();
        let nodes = (1..).zip(&listeners);
        let cluster = Cluster {
            nodes: nodes
                .map(|(id, listener)| (id, listener.local_addr().unwrap()))
                .collect(),
            depth,
        };
        drop(listeners);
        let addresses: Vec<String> = cluster
            .nodes
            .iter()
            .map(|(id, address)| format!("{id}={address}"))
            .collect();
        let mut args = vec![depth.to_string(), addresses.join(",")];
        // A file for each program, so the agents that run one share its template.
        let mut programs: Vec<&[u8]> = Vec::new();
        let path = |program: usize| dir.path().join(format!("{program}.wasm"));
        for &(agent, wasm) in agents {
            let program = programs.iter().position(|&each| each == wasm);
            let program = program.unwrap_or_else(|| {
                fs::write(path(programs.len()), wasm).unwrap();
                programs.push(wasm);
                programs.len() - 1
            });
            args.push(format!(
                "{}:{}:{}",
                agent.0,
                TENANT.0,
                path(program).display()
            ));
        }
        let mut nodes = Self {
            dir,
            cluster,
            args,
            running: BTreeMap::new(),
        };
        for id in 1..=3 {
            nodes.restart(id);
        }
        nodes
    }

    /// Starts node `id`, or starts it again from its journal.
    fn restart(&mut self, id: u64) {
        let dir = self.dir.path().join(id.to_string());
        let child = Command::new(NODE)
            .arg("node")
            .arg(dir)
            .arg(id.to_string())
            .args(&self.args)
            .spawn()
            .unwrap();
        self.running.insert(id, child);
    }

    fn kill(&mut self, id: u64) {
        let mut child = self.running.remove(&id).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

impl Drop for Nodes {
    fn drop(&mut self) {
        for child in self.running.values_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Waits for `agent`'s tally to reach `count`, failing if it passes it.
fn wait_for(client: &mut Client, agent: AgentId, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let state = client.state(agent).unwrap();
        let tally = state.get("tally").map_or(0, String::len);
        assert!(tally <= count, "counted {tally} of {count}");
        if tally == count {
            return;
        }
        assert!(Instant::now() < deadline, "counted {tally} of {count}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn node_processes_carry_mail_and_outlast_their_leaders() {
    let relay = AgentId(1);
    let counter = (2..100)
        .map(AgentId)
        .find(|&id| !Partition::of(relay, 1).holds(id))
        .unwrap();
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
    let nodes = Nodes::start(1, &[(AgentId(1), COUNTER)]);
    let mut client = Client::new(nodes.cluster.clone());
    // No gateway holds the endpoint agent 1 calls, so it waits and what is sent to it queues.
    let event = vec![0; MIB_PAYLOAD];
    let taken = (0..32)
        .take_while(|_| client.send(AgentId(1), &event).is_ok())
        .count();
    assert_eq!(taken, 16);
    assert!(matches!(client.send(AgentId(1), &event), Err(Error::Busy)));
}

/// An agent that keeps the last event it was sent at `last`, in one step.
fn last() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (import "rt" "kv_put" (func $put (param i32 i32 i32 i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "last")
            (global $len (mut i32) (i32.const 0))
            (func (export "agent_buffer") (param $len i32) (result i32)
                (global.set $len (local.get $len))
                (i32.const 16))
            (func (export "agent_step") (result i32)
                (call $put (i32.const 0) (i32.const 4) (i32.const 17)
                    (i32.sub (global.get $len) (i32.const 1)))
                (i32.const 1)))"#,
    )
    .unwrap()
}

const LOAD_AGENTS: u64 = 1_000;
const LOAD_TIME: Duration = Duration::from_secs(5);

/// The load test in `docs/measurements.md`: clients send events to the agents of three node
/// processes on this machine, each client one event at a time, as fast as they commit, and then
/// check that every event's step ran. It runs once with one partition and once with eight. Slow,
/// so it runs only when asked:
///
/// ```text
/// cargo test --release load -- --ignored --nocapture
/// ```
#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn load() {
    let wasm = last();
    let agents: Vec<_> = (1..=LOAD_AGENTS)
        .map(|id| (AgentId(id), wasm.as_slice()))
        .collect();
    for depth in [0, 3] {
        println!("partitions: {}", 1 << depth);
        let nodes = Nodes::start(depth, &agents);
        let mut client = Client::new(nodes.cluster.clone());
        // Elects every partition's leader, as 64 agents almost surely span all eight.
        for id in 1..=64 {
            client.send(AgentId(id), b"0").unwrap();
        }
        for clients in [1, 4, 16, 64] {
            load_with(&nodes.cluster, &mut client, clients);
        }
    }
}

/// Has `clients` clients send events for `LOAD_TIME`, then waits with `client` until each agent
/// has run the last event it was sent.
fn load_with(cluster: &Cluster, client: &mut Client, clients: u64) {
    let started = Instant::now();
    let sent: Vec<_> = thread::scope(|scope| {
        let senders: Vec<_> = (0..clients)
            .map(|sender| scope.spawn(move || send_for(cluster.clone(), sender, clients)))
            .collect();
        senders
            .into_iter()
            .map(|sender| sender.join().unwrap())
            .collect()
    });
    let elapsed = started.elapsed();
    for (agent, event) in sent.iter().flat_map(|(_, last)| last) {
        while client.state(*agent).unwrap().get("last") != Some(event) {
            thread::sleep(Duration::from_millis(1));
        }
    }
    let mut latencies: Vec<Duration> = sent.into_iter().flat_map(|(each, _)| each).collect();
    latencies.sort_unstable();
    let count = latencies.len();
    println!(
        "  clients {clients:>2}: {count} events committed, {:.0}/s, p50 {:.1?}, p99 {:.1?}",
        f64::from(u32::try_from(count).unwrap()) / elapsed.as_secs_f64(),
        latencies[count / 2],
        latencies[count * 99 / 100],
    );
}

/// Sends events for `LOAD_TIME` to the agents whose ids are `sender` modulo `senders`, in turn.
/// Returns how long each took to commit, and the last event each agent was sent.
fn send_for(
    cluster: Cluster,
    sender: u64,
    senders: u64,
) -> (Vec<Duration>, Vec<(AgentId, String)>) {
    let mut client = Client::new(cluster);
    let agents: Vec<_> = (1..=LOAD_AGENTS)
        .filter(|id| id % senders == sender)
        .map(AgentId)
        .collect();
    let mut latencies = Vec::new();
    let mut last = BTreeMap::new();
    let deadline = Instant::now() + LOAD_TIME;
    for (n, &agent) in (0..).zip(agents.iter().cycle()) {
        if Instant::now() >= deadline {
            break;
        }
        let event = format!("{sender}.{n}");
        let started = Instant::now();
        client.send(agent, event.as_bytes()).unwrap();
        latencies.push(started.elapsed());
        last.insert(agent, event);
    }
    (latencies, last.into_iter().collect())
}
