//! Three node processes on localhost, carrying Raft messages and mail over TCP.

use std::env;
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
    authenticated: bool,
}

impl Nodes {
    /// Starts a cluster whose partitions have depth `depth`.
    fn start(depth: u8, agents: &[(AgentId, &[u8])]) -> Self {
        Self::with_tenants(depth, agents, 1, false)
    }

    fn with_tenants(
        depth: u8,
        agents: &[(AgentId, &[u8])],
        tenants: u64,
        authenticated: bool,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        if authenticated {
            super::auth::certificates(dir.path());
        }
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
                1 + (agent.0 - 1) % tenants,
                path(program).display()
            ));
        }
        let mut nodes = Self {
            dir,
            cluster,
            args,
            running: BTreeMap::new(),
            authenticated,
        };
        for id in 1..=3 {
            nodes.restart(id);
        }
        nodes
    }

    /// Where node `id` keeps its data. Nodes that share a drive wait for each other's syncs, so
    /// `COLOSSAL_LOAD_DIRS=/a,/b,/c` gives each its own.
    fn data(&self, id: u64) -> PathBuf {
        let cluster = self.dir.path();
        match env::var("COLOSSAL_LOAD_DIRS") {
            Ok(dirs) => {
                let index = usize::try_from(id - 1).unwrap();
                let drive = dirs.split(',').nth(index).expect("a directory per node");
                Path::new(drive).join(cluster.file_name().unwrap())
            }
            Err(_) => cluster.join(id.to_string()),
        }
    }

    /// Starts node `id`, or starts it again from its journal.
    fn restart(&mut self, id: u64) {
        let dir = self.data(id);
        let mut command = Command::new(NODE);
        command
            .arg("node")
            .arg(dir)
            .arg(id.to_string())
            .args(&self.args[..2]);
        if self.authenticated {
            command
                .arg("--tls")
                .arg(self.dir.path().join(format!("node-{id}")));
        }
        let child = command.args(&self.args[2..]).spawn().unwrap();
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
        for id in 1..=3 {
            let _ = fs::remove_dir_all(self.data(id));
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
    let mut nodes = Nodes::with_tenants(0, &[(blocked, COUNTER), (counter, &tally())], 1, cold);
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
    // With no provider, the event stays behind an open invocation in the snapshot.
    client.send(blocked, &vec![1; 2 << 20]).unwrap();
    client.send(counter, b"one").unwrap();
    wait_for(&mut client, counter, 1);
    let archive = nodes
        .dir
        .path()
        .join(leader.to_string())
        .join("journal.archive/0");
    assert!(archive.is_dir(), "compacted past the missing event");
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
    let journal = nodes.dir.path().join(lagging.to_string()).join("journal");
    assert!(journal.metadata().unwrap().len() >= 2 << 20);
}

/// The event contains eight ASCII digits. Double them in guest memory until
/// the value is exactly 1 MiB. Swapping two agents' rows must fail verification.
fn large_state_agent() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (import "rt" "kv_put" (func $put (param i32 i32 i32 i32)))
            (memory (export "memory") 17)
            (data (i32.const 0) "value")
            (func (export "agent_buffer") (param i32) (result i32) (i32.const 7))
            (func (export "agent_step") (result i32)
                (local $size i32)
                (local.set $size (i32.const 8))
                (loop $double
                    (memory.copy (i32.add (i32.const 8) (local.get $size))
                        (i32.const 8) (local.get $size))
                    (local.set $size (i32.mul (local.get $size) (i32.const 2)))
                    (br_if $double (i32.lt_u (local.get $size) (i32.const 1048576))))
                (call $put (i32.const 0) (i32.const 5) (i32.const 8) (local.get $size))
                (i32.const 1)))"#,
    )
    .unwrap()
}

fn check_large_state(client: &mut Client, leader: u64, mib: u64, populate: bool) {
    for id in 1..=mib {
        let digits = format!("{id:08}");
        let agent = AgentId(id);
        if populate {
            client.send(agent, digits.as_bytes()).unwrap();
        }
        loop {
            let state = client.state(agent).unwrap();
            assert_eq!(client.leader(agent), Some(leader), "agent {id}");
            if populate && state.is_empty() {
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            assert_eq!(state.len(), 1, "agent {id}");
            assert!(
                state["value"] == digits.repeat(1 << 17),
                "bad value for agent {id}"
            );
            break;
        }
    }
}

/// Keep ownership of the node processes on the test thread, so a timed-out
/// client cannot leave a cluster running.
fn timed_phase<T: Send + 'static>(
    name: &str,
    seconds: u64,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    let started = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel();
    let task = thread::spawn(move || {
        let result = work();
        let _ = tx.send(());
        result
    });
    if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
        rx.recv_timeout(Duration::from_secs(seconds))
    {
        panic!("{name} timed out after {seconds} seconds");
    }
    let result = task
        .join()
        .unwrap_or_else(|error| std::panic::resume_unwind(error));
    println!("snapshot {name}: {:.3?}", started.elapsed());
    result
}

/// `COLOSSAL_SNAPSHOT_MIB` controls the number of 1 MiB values. The default
/// exceeds the previous whole-image ceiling, and needs several GiB of disk.
#[test]
#[ignore = "large replicated state and recovery measurement, run with --release"]
fn large_state_snapshot() {
    let mib = setting("COLOSSAL_SNAPSHOT_MIB", 272, 1024);
    let wasm = large_state_agent();
    let mut agents: Vec<_> = (1..=mib).map(|id| (AgentId(id), wasm.as_slice())).collect();
    let marker = AgentId(mib + 1);
    let counter = tally();
    agents.push((marker, &counter));
    let mut nodes = Nodes::start(0, &agents);
    let cluster = nodes.cluster.clone();
    let leader = timed_phase("initial election", 30, move || {
        let mut client = Client::new(cluster);
        client.send(marker, b"before").unwrap();
        wait_for(&mut client, marker, 1);
        client.leader(marker).unwrap()
    });
    let mut others = (1..=3).filter(|id| *id != leader);
    let lagging = others.next().unwrap();
    let healthy = others.next().unwrap();
    nodes.kill(lagging);
    println!(
        "snapshot {mib} MiB, leader pid={}",
        nodes.running[&leader].id()
    );
    let cluster = nodes.cluster.clone();
    timed_phase("populate and verify", 60 + mib, move || {
        let mut client = Client::new(cluster);
        check_large_state(&mut client, leader, mib, true);
    });
    let archive = nodes
        .dir
        .path()
        .join(leader.to_string())
        .join("journal.archive/0");
    let archived: u64 = fs::read_dir(archive)
        .unwrap()
        .map(|file| file.unwrap().metadata().unwrap().len())
        .sum();
    assert!(archived >= mib << 20, "only {archived} bytes archived");

    // No other voter can form a quorum with the leader. A new committed
    // marker proves the missing replica accepted the compacted prefix.
    nodes.kill(healthy);
    nodes.restart(lagging);
    println!(
        "snapshot restored peer pid={}",
        nodes.running[&lagging].id()
    );
    let cluster = nodes.cluster.clone();
    timed_phase("catch-up and fresh write", 120, move || {
        let mut client = Client::new(cluster);
        client.send(marker, b"after").unwrap();
        wait_for(&mut client, marker, 2);
    });

    let wal = nodes.dir.path().join(lagging.to_string()).join("journal");
    let wal_bytes = wal.metadata().unwrap().len();
    assert!(
        wal_bytes < 2 << 20,
        "store copied into a {wal_bytes} byte WAL"
    );

    // Kill every process. Only the restored peer has the second marker
    // among the two we now start, so it must lead and serve the state.
    nodes.kill(leader);
    nodes.kill(lagging);
    nodes.restart(lagging);
    nodes.restart(healthy);
    let cluster = nodes.cluster.clone();
    timed_phase("restart and verify", 60 + mib, move || {
        let mut client = Client::new(cluster);
        wait_for(&mut client, marker, 2);
        assert_eq!(client.leader(marker), Some(lagging));
        check_large_state(&mut client, lagging, mib, false);
    });
}

#[test]
fn restoring_all_voters_preserves_authenticated_retries_and_mail() {
    let relay = AgentId(1);
    let counter = (2..100)
        .map(AgentId)
        .find(|&id| !Partition::of(relay, 1).holds(id))
        .unwrap();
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

/// Count in eight ASCII digits so each step's state stays the same size. Events start with
/// the expected count. Persist any mismatch, even if later steps restore the count and last
/// event (for example a dropped event followed by a duplicate).
fn load_agent() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (import "rt" "kv_get" (func $get (param i32 i32 i32 i32) (result i32)))
            (import "rt" "kv_put" (func $put (param i32 i32 i32 i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "lastcountbad")
            (data (i32.const 16) "00000000")
            (global $len (mut i32) (i32.const 0))
            (func (export "agent_buffer") (param $len i32) (result i32)
                (global.set $len (local.get $len))
                (i32.const 32))
            (func (export "agent_step") (result i32)
                (local $p i32)
                (drop (call $get (i32.const 4) (i32.const 5) (i32.const 16) (i32.const 8)))
                (local.set $p (i32.const 23))
                (loop $carry
                    (if (i32.eq (i32.load8_u (local.get $p)) (i32.const 57))
                        (then
                            (i32.store8 (local.get $p) (i32.const 48))
                            (local.set $p (i32.sub (local.get $p) (i32.const 1)))
                            (br $carry))))
                (i32.store8 (local.get $p)
                    (i32.add (i32.load8_u (local.get $p)) (i32.const 1)))
                (if (i64.ne (i64.load (i32.const 16)) (i64.load (i32.const 33)))
                    (then (call $put (i32.const 9) (i32.const 3) (i32.const 9) (i32.const 3))))
                (call $put (i32.const 4) (i32.const 5) (i32.const 16) (i32.const 8))
                (call $put (i32.const 0) (i32.const 4) (i32.const 33)
                    (i32.sub (global.get $len) (i32.const 1)))
                (i32.const 1)))"#,
    )
    .unwrap()
}

fn event(agent: AgentId, sequence: u32) -> String {
    assert!(sequence < 100_000_000);
    format!("{sequence:08}/{agent}")
}

#[test]
fn the_load_agent_detects_a_missing_step_even_if_a_duplicate_hides_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = open(&dir.path().join("journal"), &[&load_agent()]);
    let id = AgentId(1);
    for seq in 1..=10 {
        runtime.send(id, event(id, seq).as_bytes()).unwrap();
    }
    runtime.run().unwrap();
    let state = runtime.state(id).unwrap();
    assert_eq!(state["count"], "00000010");
    assert!(!state.contains_key("bad"));
    for seq in [12, 12, 13] {
        runtime.send(id, event(id, seq).as_bytes()).unwrap();
    }
    runtime.run().unwrap();
    let state = runtime.state(id).unwrap();
    assert_eq!(state["count"], "00000013");
    assert_eq!(state["last"], event(id, 13));
    assert!(state.contains_key("bad"));
}

const LOAD_AGENTS: u64 = 1_000;
fn setting(key: &str, default: u64, max: u64) -> u64 {
    let value = env::var(key).map_or(default, |s| s.parse().unwrap());
    assert!(
        (1..=max).contains(&value),
        "{key} must be between 1 and {max}"
    );
    value
}
type Counts = BTreeMap<AgentId, u32>;

/// `cargo test --release --test runtime network::load -- --ignored --exact --nocapture`
/// runs both depths on loopback. For separate hosts, set `COLOSSAL_LOAD_EXPORT=1` to only
/// write target/load.wasm. Install it as agents 1..=1000, tenant 1, on three fresh nodes.
/// Run the same test with `COLOSSAL_LOAD_NODES=host1:port,host2:port,host3:port` in node id
/// order and `COLOSSAL_LOAD_DEPTH` matching the cluster (0 or 3). Use a fresh cluster per run.
#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn load() {
    use std::net::ToSocketAddrs;

    let wasm = load_agent();
    if env::var("COLOSSAL_LOAD_EXPORT").as_deref() == Ok("1") {
        fs::create_dir_all("target").unwrap();
        fs::write("target/load.wasm", wasm).unwrap();
        return;
    }
    if let Ok(hosts) = env::var("COLOSSAL_LOAD_NODES") {
        let depth = env::var("COLOSSAL_LOAD_DEPTH").unwrap().parse().unwrap();
        assert!(matches!(depth, 0 | 3));
        let nodes: BTreeMap<_, _> = (1..)
            .zip(hosts.split(',').map(|host| {
                host.trim()
                    .to_socket_addrs()
                    .unwrap()
                    .next()
                    .expect("node address")
            }))
            .collect();
        assert_eq!(nodes.len(), 3, "expected three host:port pairs");
        let cluster = Cluster { nodes, depth };
        if let Ok(path) = env::var("COLOSSAL_LOAD_VERIFY") {
            let expected = read_counts(&fs::read_to_string(path).unwrap(), cluster.depth);
            let total: u64 = expected.values().copied().map(u64::from).sum();
            verify(cluster, expected);
            println!("verified {total} inputs after restart");
            return;
        }
        run_load(&cluster, None);
        return;
    }
    let agents: Vec<_> = (1..=LOAD_AGENTS)
        .map(|id| (AgentId(id), wasm.as_slice()))
        .collect();
    assert!(env::var_os("COLOSSAL_LOAD_VERIFY").is_none());
    assert!(env::var_os("COLOSSAL_LOAD_SAVE").is_none());
    let tenants = setting("COLOSSAL_LOAD_TENANTS", 1, 8);
    let depths =
        env::var("COLOSSAL_LOAD_DEPTH").map_or_else(|_| vec![0, 3], |s| vec![s.parse().unwrap()]);
    for depth in depths {
        assert!(matches!(depth, 0 | 3));
        let mut nodes = Nodes::with_tenants(depth, &agents, tenants, false);
        run_load(&nodes.cluster.clone(), Some(&mut nodes));
    }
}

/// Exercise the same TLS client and recovery manifest as the Linux runner. This
/// kills processes after drain. The separate restart setting tests an undrained stop.
#[test]
#[ignore = "an authenticated load and restart drill, run with --release"]
fn authenticated_restart() {
    let wasm = load_agent();
    let agents: Vec<_> = (1..=LOAD_AGENTS)
        .map(|id| (AgentId(id), wasm.as_slice()))
        .collect();
    let mut nodes = Nodes::with_tenants(3, &agents, 2, true);
    let addresses = nodes
        .cluster
        .nodes
        .values()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let root = nodes.dir.path().to_owned();
    let principals = format!(
        "{},{}",
        root.join("first").display(),
        root.join("other").display()
    );
    let run = |action: &str| {
        let status = Command::new(env::current_exe().unwrap())
            .args(["network::load", "--ignored", "--exact", "--nocapture"])
            .env_remove("COLOSSAL_LOAD_EXPORT")
            .env_remove("COLOSSAL_LOAD_SAVE")
            .env_remove("COLOSSAL_LOAD_VERIFY")
            .env_remove("COLOSSAL_LOAD_RESTART")
            .env("COLOSSAL_LOAD_NODES", &addresses)
            .env("COLOSSAL_LOAD_TLS", &principals)
            .env("COLOSSAL_LOAD_DEPTH", "3")
            .env("COLOSSAL_LOAD_TENANTS", "2")
            .env(action, root.join("counts"))
            .status()
            .unwrap();
        assert!(status.success(), "load subprocess failed during {action}");
    };
    run("COLOSSAL_LOAD_SAVE");
    for id in 1..=3 {
        nodes.kill(id);
    }
    for id in 1..=3 {
        nodes.restart(id);
    }
    run("COLOSSAL_LOAD_VERIFY");
}

/// Capture every agent, including those with no acknowledged inputs. A partial
/// manifest, missing trailing lines or the wrong topology must fail the drill.
fn write_counts(path: &str, expected: &Counts, depth: u8) {
    use std::io::Write;
    let mut file = fs::File::create_new(path).unwrap();
    writeln!(file, "colossal-load-v1 {depth}").unwrap();
    for id in (1..=LOAD_AGENTS).map(AgentId) {
        writeln!(file, "{id} {}", expected.get(&id).copied().unwrap_or(0)).unwrap();
    }
    file.sync_all().unwrap();
}

fn read_counts(text: &str, depth: u8) -> Counts {
    let mut lines = text.lines();
    assert_eq!(lines.next().unwrap(), format!("colossal-load-v1 {depth}"));
    let counts: Counts = (1..=LOAD_AGENTS)
        .map(|id| {
            let (agent, count) = lines.next().unwrap().split_once(' ').unwrap();
            assert_eq!(agent.parse::<u64>().unwrap(), id);
            (AgentId(id), count.parse().unwrap())
        })
        .collect();
    assert!(lines.next().is_none());
    assert!(counts.values().any(|&n| n > 0));
    counts
}

#[test]
fn recovery_counts_cover_idle_agents_too() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("counts");
    write_counts(path.to_str().unwrap(), &Counts::from([(AgentId(3), 17)]), 3);
    let counts = read_counts(&fs::read_to_string(path).unwrap(), 3);
    assert_eq!(counts[&AgentId(3)], 17);
    assert_eq!(counts[&AgentId(LOAD_AGENTS)], 0);
}

/// One principal per tenant. Each sender opens sockets only for agents it owns.
struct LoadClients(Vec<Client>);

impl LoadClients {
    fn new(cluster: &Cluster) -> Self {
        match env::var("COLOSSAL_LOAD_TLS") {
            Ok(paths) => {
                let clients: Vec<_> = paths
                    .split(',')
                    .map(|dir| Client::with_tls(cluster.clone(), Path::new(dir)).unwrap())
                    .collect();
                assert_eq!(clients.len() as u64, setting("COLOSSAL_LOAD_TENANTS", 1, 8));
                Self(clients)
            }
            Err(env::VarError::NotPresent) => Self(vec![Client::new(cluster.clone())]),
            Err(error) => panic!("invalid TLS path: {error}"),
        }
    }

    fn tenant(&self, agent: AgentId) -> usize {
        usize::try_from((agent.0 - 1) % self.0.len() as u64).unwrap()
    }

    fn for_agent(&mut self, agent: AgentId) -> &mut Client {
        let index = self.tenant(agent);
        &mut self.0[index]
    }
}

fn run_load(cluster: &Cluster, mut local: Option<&mut Nodes>) {
    println!(
        "partitions: {}, nodes: {:?}",
        1 << cluster.depth,
        cluster.nodes
    );
    let mut expected = Counts::new();
    let mut client = LoadClients::new(cluster);
    for id in (1..=64).map(AgentId) {
        client
            .for_agent(id)
            .send(id, event(id, 1).as_bytes())
            .unwrap();
        expected.insert(id, 1);
    }
    verify(cluster.clone(), expected.clone());
    let clients = if env::var_os("COLOSSAL_LOAD_CLIENTS").is_some() {
        vec![setting("COLOSSAL_LOAD_CLIENTS", 64, LOAD_AGENTS)]
    } else {
        vec![1, 4, 16, 64]
    };
    let rounds = setting("COLOSSAL_LOAD_ROUNDS", 1, 100);
    for round in 1..=rounds {
        for &count in &clients {
            let last = round == rounds && Some(&count) == clients.last();
            load_with(cluster, &mut expected, count, |expected| {
                if !last {
                    return;
                }
                if let Ok(path) = env::var("COLOSSAL_LOAD_SAVE") {
                    write_counts(&path, expected, cluster.depth);
                }
                if env::var("COLOSSAL_LOAD_RESTART").as_deref() == Ok("1") {
                    let nodes = local.as_mut().expect("restart is for child processes only");
                    for id in 1..=3 {
                        nodes.kill(id);
                    }
                    for id in 1..=3 {
                        nodes.restart(id);
                    }
                }
            });
        }
    }
}

/// Keep a wall-clock deadline even if a read is retrying after a connection failure.
fn verify(cluster: Cluster, expected: Counts) {
    let (done, completed) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        let mut clients = LoadClients::new(&cluster);
        for (agent, count) in expected {
            let client = clients.for_agent(agent);
            loop {
                let state = client.state(agent).unwrap();
                let ran = state.get("count").map_or(0, |n| n.parse::<u32>().unwrap());
                assert!(
                    !state.contains_key("bad"),
                    "sequence mismatch on agent {agent}"
                );
                assert!(ran <= count, "agent {agent} ran {ran} of {count}");
                if ran == count {
                    if count == 0 {
                        assert!(state.is_empty());
                    } else {
                        assert_eq!(state["last"], event(agent, count), "agent {agent}");
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
        done.send(()).unwrap();
    });
    if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
        completed.recv_timeout(Duration::from_secs(60))
    {
        panic!("agent steps failed to drain and verify within 60 seconds");
    }
    reader.join().unwrap();
}

/// Measure input acknowledgements separately from the time through verifying execution.
fn load_with(
    cluster: &Cluster,
    expected: &mut Counts,
    clients: u64,
    after_send: impl FnOnce(&Counts),
) {
    let warm = env::var("COLOSSAL_LOAD_WARM").as_deref() == Ok("1");
    let preparing = Instant::now();
    let senders: Vec<_> = thread::scope(|scope| {
        let building: Vec<_> = (0..clients)
            .map(|sender| {
                scope.spawn(move || {
                    let mut client = LoadClients::new(cluster);
                    if warm {
                        let mut seen = std::collections::BTreeSet::new();
                        for agent in assigned(sender, clients) {
                            if seen
                                .insert((client.tenant(agent), Partition::of(agent, cluster.depth)))
                            {
                                client.for_agent(agent).state(agent).unwrap();
                            }
                        }
                    }
                    (sender, client)
                })
            })
            .collect();
        building
            .into_iter()
            .map(|task| task.join().unwrap())
            .collect()
    });
    println!("  warm {warm}, preparation {:.3?}", preparing.elapsed());
    let started = Instant::now();
    let sent: Vec<_> = thread::scope(|scope| {
        let prior = &*expected;
        let senders: Vec<_> = senders
            .into_iter()
            .map(|(sender, client)| scope.spawn(move || send_for(client, sender, clients, prior)))
            .collect();
        senders
            .into_iter()
            .map(|sender| sender.join().unwrap())
            .collect()
    });
    let elapsed = started.elapsed();
    let mut latencies = Vec::new();
    for (each, counts) in sent {
        expected.extend(counts);
        latencies.extend(each);
    }
    after_send(expected);
    // Keep acknowledgement measurements even when the subsequent drain times out.
    latencies.sort_unstable();
    let count = latencies.len();
    let inputs = f64::from(u32::try_from(count).unwrap());
    println!(
        "  clients {clients:>2}: {count} input commits in {elapsed:.3?}, {:.0} commits/s, \
         ack p50 {:.2?}, p99 {:.2?}",
        inputs / elapsed.as_secs_f64(),
        latencies[count.div_ceil(2) - 1],
        latencies[(count * 99).div_ceil(100) - 1],
    );
    verify(cluster.clone(), expected.clone());
    let verified = started.elapsed();
    println!(
        "  clients {clients:>2}: {verified:.3?} through verification, {:.1} verified inputs/s, \
         {:.3?} after acknowledgements",
        inputs / verified.as_secs_f64(),
        verified.saturating_sub(elapsed),
    );
}

/// Each sender owns disjoint agents during a batch. Continue their sequences from the
/// preceding batch, even when the number of senders changes.
fn assigned(sender: u64, senders: u64) -> impl Iterator<Item = AgentId> + Clone {
    (1..=LOAD_AGENTS)
        .filter(move |id| id % senders == sender)
        .map(AgentId)
}

fn send_for(
    mut client: LoadClients,
    sender: u64,
    senders: u64,
    prior: &Counts,
) -> (Vec<Duration>, Counts) {
    let agents = assigned(sender, senders);
    let mut latencies = Vec::new();
    let mut counts = Counts::new();
    let deadline = Instant::now() + Duration::from_secs(setting("COLOSSAL_LOAD_SECONDS", 5, 3600));
    for agent in agents.cycle() {
        if Instant::now() >= deadline {
            break;
        }
        let seq = counts
            .entry(agent)
            .or_insert_with(|| prior.get(&agent).copied().unwrap_or(0));
        *seq += 1;
        let input = event(agent, *seq);
        let started = Instant::now();
        client
            .for_agent(agent)
            .send(agent, input.as_bytes())
            .unwrap();
        latencies.push(started.elapsed());
    }
    (latencies, counts)
}
