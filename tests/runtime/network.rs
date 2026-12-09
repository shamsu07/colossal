//! Three node processes on localhost, carrying Raft messages and mail over TCP.

use std::net::TcpListener;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use colossal::{Client, Cluster};

use super::*;

const NODE: &str = env!("CARGO_BIN_EXE_colossal");

/// An agent that counts its events as a run of x's at `tally`.
fn tally() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (import "rt" "kv_get" (func $get (param i32 i32 i32 i32) (result i32)))
            (import "rt" "kv_put" (func $put (param i32 i32 i32 i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "tally")
            (func (export "agent_buffer") (param i32) (result i32)
                (i32.const 1024))
            (func (export "agent_step") (result i32)
                (local $len i32)
                (local.set $len (call $get (i32.const 0) (i32.const 5) (i32.const 16) (i32.const 1000)))
                (if (i32.lt_s (local.get $len) (i32.const 0))
                    (then (local.set $len (i32.const 0))))
                (i32.store8 (i32.add (i32.const 16) (local.get $len)) (i32.const 120))
                (call $put (i32.const 0) (i32.const 5) (i32.const 16)
                    (i32.add (local.get $len) (i32.const 1)))
                (i32.const 1)))"#,
    )
    .unwrap()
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
    fn start(agents: &[(AgentId, &[u8])]) -> Self {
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
            depth: 1,
        };
        drop(listeners);
        let addresses: Vec<String> = cluster
            .nodes
            .iter()
            .map(|(id, address)| format!("{id}={address}"))
            .collect();
        let mut args = vec!["1".into(), addresses.join(",")];
        for (agent, wasm) in agents {
            let path = dir.path().join(format!("{}.wasm", agent.0));
            fs::write(&path, wasm).unwrap();
            args.push(format!("{}:{}:{}", agent.0, TENANT.0, path.display()));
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

    /// Starts node `id`, or starts it again from its journals.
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
    let mut nodes = Nodes::start(&[(relay, &super::relay()), (counter, &tally())]);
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
