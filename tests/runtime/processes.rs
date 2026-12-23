//! Node processes on localhost for tests to start, kill and restart. Dropping them kills them and
//! removes their data.

use std::env;
use std::net::TcpListener;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use colossal::{Client, Cluster};

use super::*;

/// Nodes 1 to 3 on ports the system chose a moment ago, which nothing else on localhost should
/// take first. Each port is free once its listener drops.
pub(super) fn localhost_cluster(depth: u8) -> (Cluster, Vec<TcpListener>) {
    let listeners: Vec<_> = (0..3)
        .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let nodes = (1..)
        .zip(&listeners)
        .map(|(id, listener)| (id, listener.local_addr().unwrap()))
        .collect();
    (Cluster { nodes, depth }, listeners)
}

/// The cluster's nodes, as `colossal node` takes them.
pub(super) fn node_list(cluster: &Cluster) -> String {
    let nodes = cluster.nodes.iter();
    let nodes: Vec<_> = nodes
        .map(|(id, address)| format!("{id}={address}"))
        .collect();
    nodes.join(",")
}

/// Node processes 1 to 3, killed when dropped.
pub(super) struct Nodes {
    pub(super) dir: tempfile::TempDir,
    pub(super) cluster: Cluster,
    /// `colossal node`'s arguments after the node's id.
    args: Vec<String>,
    pub(super) running: BTreeMap<u64, Child>,
    authenticated: bool,
}

impl Nodes {
    /// Starts a cluster whose partitions have depth `depth`.
    pub(super) fn start(depth: u8, agents: &[(AgentId, &[u8])]) -> Self {
        Self::with_tenants(depth, agents, 1, false)
    }

    pub(super) fn with_tenants(
        depth: u8,
        agents: &[(AgentId, &[u8])],
        tenants: u64,
        authenticated: bool,
    ) -> Self {
        Self::prepare(depth, agents, tenants, authenticated).started()
    }

    /// Nodes yet to be [`started`](Nodes::started).
    pub(super) fn prepare(
        depth: u8,
        agents: &[(AgentId, &[u8])],
        tenants: u64,
        authenticated: bool,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        if authenticated {
            super::auth::certificates(dir.path());
        }
        let (cluster, listeners) = localhost_cluster(depth);
        drop(listeners);
        let mut args = vec![depth.to_string(), node_list(&cluster)];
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
        Self {
            dir,
            cluster,
            args,
            running: BTreeMap::new(),
            authenticated,
        }
    }

    /// Has tenant 1's calls go to a provider that never answers, for as long as the listener lives.
    pub(super) fn silent_provider(&mut self) -> TcpListener {
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", silent.local_addr().unwrap());
        self.endpoints(
            "--idempotent-endpoints",
            &format!("1\tamount\t{url}\tnone\n"),
        );
        silent
    }

    /// Gives the nodes the endpoints in `lines`, with the `flag` that says what kind they are.
    pub(super) fn endpoints(&mut self, flag: &str, lines: &str) {
        let file = self.dir.path().join("endpoints");
        fs::write(&file, lines).unwrap();
        let endpoints = [flag.into(), file.display().to_string()];
        self.args.splice(2..2, endpoints);
    }

    pub(super) fn started(mut self) -> Self {
        for id in 1..=3 {
            self.restart(id);
        }
        self
    }

    /// Where node `id` keeps its data. Nodes that share a drive wait for each other's syncs, so
    /// `COLOSSAL_LOAD_DIRS=/a,/b,/c` gives each its own.
    pub(super) fn data(&self, id: u64) -> PathBuf {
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

    /// Waits until node `id` has archived `bytes` of partition 0, which it does behind its commits.
    pub(super) fn wait_for_archive(&self, id: u64, bytes: u64) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.archived(id) < bytes {
            assert!(Instant::now() < deadline, "archived {}", self.archived(id));
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn archived(&self, id: u64) -> u64 {
        let files = fs::read_dir(self.data(id).join("journal.archive/0"));
        files
            .into_iter()
            .flatten()
            .map(|file| file.unwrap().metadata().unwrap().len())
            .sum()
    }

    /// Starts node `id`, or starts it again from its journal.
    pub(super) fn restart(&mut self, id: u64) {
        let dir = self.data(id);
        let mut command = Command::new(COLOSSAL);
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

    /// The agents, as `colossal node` and `colossal replay` take them.
    pub(super) fn agents(&self) -> &[String] {
        let is_agent = |arg: &String| arg.contains(".wasm");
        let first = self.args.iter().position(is_agent).unwrap();
        &self.args[first..]
    }

    pub(super) fn kill(&mut self, id: u64) {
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
pub(super) fn wait_for(client: &mut Client, agent: AgentId, count: usize) {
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
