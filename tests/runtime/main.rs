//! The runtime through its public API, with agents running in real worker processes.

mod admission;
mod auth;
mod gateway;
mod isolation;
mod load;
mod maintenance;
mod network;
mod partitions;
mod processes;
mod recovery;
mod replay;
mod simulation;

use std::collections::BTreeMap;
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use colossal::{
    AgentId, Call, Error, Handle, Letter, Mail, Message, Partition, Receipt, RequestId, Runtime,
    Template, TenantId, Workers, replay,
};

/// Built by `build.rs`.
const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));
const WORKER: &str = env!("CARGO_BIN_EXE_colossal-worker");
const TENANT: TenantId = TenantId(1);

/// Each event counts its payload and a 32-byte envelope against the tenant's 16 MiB budget.
const MIB_PAYLOAD: usize = (1 << 20) - 32;

/// A runtime with workers of its own, which runs its agents' steps as a partition run alone does.
struct Runner {
    runtime: Runtime,
    workers: Workers,
}

impl Runner {
    fn new(runtime: Runtime, worker: &str) -> Self {
        let workers = Workers::new(Path::new(worker));
        Self { runtime, workers }
    }

    fn run(&mut self) -> colossal::Result<Vec<Call>> {
        self.runtime.run(&mut self.workers)
    }
}

impl Deref for Runner {
    type Target = Runtime;

    fn deref(&self) -> &Runtime {
        &self.runtime
    }
}

impl DerefMut for Runner {
    fn deref_mut(&mut self) -> &mut Runtime {
        &mut self.runtime
    }
}

/// A one-node group running agents in `worker`, already leading.
fn lone_node(path: &Path, worker: &str) -> Runner {
    let mut runtime = Runtime::open(path, Partition::ALL, 1, &[1]).unwrap();
    runtime.campaign().unwrap();
    Runner::new(runtime, worker)
}

/// A lone leader with `agents` as agents 1, 2, ….
fn open(path: &Path, agents: &[&[u8]]) -> Runner {
    let mut runtime = lone_node(path, WORKER);
    for (id, wasm) in (1..).zip(agents) {
        runtime
            .add(AgentId(id), TENANT, &Template::new(wasm))
            .unwrap();
    }
    runtime
}

/// Whether the journal at `path` has trimmed its log behind a snapshot, which moves what it trims
/// to the archive.
fn trimmed(path: &Path) -> bool {
    path.with_extension("archive").exists()
}

fn count(runtime: &Runtime, id: AgentId) -> Option<String> {
    runtime.state(id).ok()?.remove("count")
}

fn bounced(runtime: &Runtime, id: AgentId) -> Option<String> {
    runtime.state(id).ok()?.remove("bounced")
}

/// Fills 16 MiB including the open event, returning the counter's outstanding call.
fn fill_backlog(runtime: &mut Runner, id: AgentId) -> Call {
    let event = vec![0; MIB_PAYLOAD];
    runtime.send(id, &event).unwrap();
    let call = amount_call(runtime, id);
    let taken = (0..32)
        .take_while(|_| runtime.send(id, &event).is_ok())
        .count();
    assert_eq!(taken, 15);
    assert!(matches!(runtime.send(id, &[]), Err(Error::Busy)));
    call
}

/// Runs `runtime`, expecting one call: agent `id` asking for an amount.
fn amount_call(runtime: &mut Runner, id: AgentId) -> Call {
    let mut calls = runtime.run().unwrap();
    assert_eq!(calls.len(), 1);
    let call = calls.remove(0);
    assert_eq!((call.agent, call.request.as_slice()), (id, &b"amount"[..]));
    call
}

/// Nodes 1 to 3, each with the counter as agent 1 and the tally as agent 2, and a network that
/// carries messages only when the test says so.
struct Cluster {
    dir: tempfile::TempDir,
    templates: [Template; 2],
    nodes: BTreeMap<u64, Runner>,
}

impl Cluster {
    fn new() -> Self {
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
    fn start(&mut self, id: u64) {
        self.nodes.remove(&id);
        let path = self.dir.path().join(format!("node{id}"));
        let mut node = Runtime::open(&path, Partition::ALL, id, &[1, 2, 3]).unwrap();
        for (id, template) in (1..).map(AgentId).zip(&self.templates) {
            node.add(id, TENANT, template).unwrap();
        }
        self.nodes.insert(id, Runner::new(node, WORKER));
    }

    fn node(&mut self, id: u64) -> &mut Runner {
        self.nodes.get_mut(&id).unwrap()
    }

    /// Delivers one round of messages over the links `link` allows, losing the rest. Returns
    /// whether any were sent.
    fn round(&mut self, link: impl Fn(u64, u64) -> bool) -> bool {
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

    fn settle(&mut self, link: impl Fn(u64, u64) -> bool) {
        while self.round(&link) {}
    }
}

fn all(_: u64, _: u64) -> bool {
    true
}

/// An agent that sends what follows the first 8 bytes of each event through the handle they hold
/// (see [`forward`]), and keeps the last message that bounced at `bounced`.
fn relay() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (import "rt" "send" (func $send (param i64 i32 i32)))
            (import "rt" "kv_put" (func $put (param i32 i32 i32 i32)))
            (memory (export "memory") 32)
            (data (i32.const 0) "bounced")
            (global $len (mut i32) (i32.const 0))
            (func (export "agent_buffer") (param $len i32) (result i32)
                (global.set $len (local.get $len))
                (i32.const 16))
            (func (export "agent_step") (result i32)
                (if (i32.eq (i32.load8_u (i32.const 16)) (i32.const 2))
                    (then (call $put (i32.const 0) (i32.const 7) (i32.const 25)
                        (i32.sub (global.get $len) (i32.const 9))))
                    (else (call $send (i64.load (i32.const 17)) (i32.const 25)
                        (i32.sub (global.get $len) (i32.const 9)))))
                (i32.const 1)))"#,
    )
    .unwrap()
}

/// An agent that counts its events as a run of x's at `tally`.
fn tally() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (import "rt" "kv_get" (func $get (param i32 i32 i32 i32) (result i32)))
            (import "rt" "kv_put" (func $put (param i32 i32 i32 i32)))
            (memory (export "memory") 16)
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

/// An event that has the relay send `message` through `handle`.
fn forward(handle: Handle, message: &[u8]) -> Vec<u8> {
    [&handle.0.to_le_bytes(), message].concat()
}

#[test]
fn increments_queue_behind_the_open_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = open(&dir.path().join("journal"), &[COUNTER]);
    runtime.send(AgentId(1), b"increment").unwrap();
    runtime.send(AgentId(1), b"increment").unwrap();

    let first = amount_call(&mut runtime, AgentId(1));
    runtime.resume(&first, b"1").unwrap();
    let second = amount_call(&mut runtime, AgentId(1));
    assert_ne!(first.id, second.id);
    assert!(
        matches!(runtime.resume(&first, b"1"), Err(Error::NotWaiting { .. })),
        "a late duplicate answer is refused"
    );
    runtime.resume(&second, b"1").unwrap();
    assert!(runtime.run().unwrap().is_empty());

    assert_eq!(count(&runtime, AgentId(1)), Some("2".into()));
    assert!(
        runtime.resume(&second, b"1").is_err(),
        "nothing waits for a result"
    );
}

#[test]
fn input_sent_again_under_its_request_id_is_taken_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let tallied = |runtime: &Runtime| runtime.state(AgentId(1)).unwrap()["tally"].clone();
    let mut runtime = open(&path, &[&tally()]);
    let (first, second) = (RequestId(1), RequestId(2));
    runtime.send_once(first, AgentId(1), b"one").unwrap();
    runtime.send_once(first, AgentId(1), b"one").unwrap();
    runtime.run().unwrap();
    runtime.send_once(first, AgentId(1), b"one").unwrap();
    runtime.send_once(second, AgentId(1), b"two").unwrap();
    runtime.run().unwrap();
    assert_eq!(tallied(&runtime), "xx");

    drop(runtime);
    let mut runtime = open(&path, &[&tally()]);
    runtime.send_once(second, AgentId(1), b"two").unwrap();
    runtime.run().unwrap();
    assert_eq!(tallied(&runtime), "xx", "remembered across a restart");
    assert!(matches!(
        runtime.send_once(second, AgentId(1), b"other"),
        Err(Error::RequestReused(RequestId(2)))
    ));
}

#[test]
fn restart_while_waiting_loses_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[COUNTER]);
    runtime.send(AgentId(1), b"increment").unwrap();
    runtime.send(AgentId(1), b"increment").unwrap();

    let mut calls = runtime.run().unwrap();
    while !calls.is_empty() {
        // Crash before the answer: the restart must release the same call.
        drop(runtime);
        runtime = open(&path, &[COUNTER]);
        assert_eq!(runtime.run().unwrap(), calls);
        runtime.resume(&calls[0], b"1").unwrap();
        calls = runtime.run().unwrap();
    }
    drop(runtime);
    assert_eq!(
        count(&open(&path, &[COUNTER]), AgentId(1)),
        Some("2".into())
    );
}

#[test]
fn a_restart_starts_from_a_snapshot_and_the_entries_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[COUNTER]);
    let event = vec![b'x'; 8 << 10];
    let mut call = None;
    for _ in 0..32 {
        if let Some(call) = call {
            runtime.resume(&call, b"1").unwrap();
        }
        runtime.send(AgentId(1), &event).unwrap();
        call = Some(amount_call(&mut runtime, AgentId(1)));
    }
    assert!(trimmed(&path), "never snapshotted");

    // The invocation left open replays from the snapshot: it waits on the same call.
    drop(runtime);
    let mut runtime = open(&path, &[COUNTER]);
    assert_eq!(count(&runtime, AgentId(1)), Some("31".into()));
    let calls = runtime.run().unwrap();
    assert_eq!(calls, [call.unwrap()]);
    runtime.resume(&calls[0], b"1").unwrap();
    runtime.run().unwrap();
    assert_eq!(count(&runtime, AgentId(1)), Some("32".into()));
}

#[test]
fn a_crash_that_loses_the_stores_last_writes_loses_no_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let store = path.with_extension("store");
    let mut runtime = open(&path, &[COUNTER, COUNTER]);
    let increment = |runtime: &mut Runner, id: AgentId, event: &[u8]| {
        runtime.send(id, event).unwrap();
        let call = amount_call(runtime, id);
        runtime.resume(&call, b"1").unwrap();
        runtime.run().unwrap();
    };
    increment(&mut runtime, AgentId(1), b"increment");
    // Agent 2 fills the journal until it is trimmed behind a snapshot that holds all agent 1
    // wrote. The store is synced first.
    // Trimming one group archives its entries. The shared file only shrinks on a
    // later whole-file rewrite, which this test does not need to force.
    let mut increments = 0;
    while !trimmed(&path) {
        assert!(increments < 16, "the partition never compacted");
        increment(&mut runtime, AgentId(2), &[b'x'; 8 << 10]);
        increments += 1;
    }

    // A crash keeps only what the store has synced, as this copy does.
    let crashed = dir.path().join("crashed");
    fs::copy(&store, &crashed).unwrap();
    increment(&mut runtime, AgentId(2), b"increment");
    drop(runtime);
    fs::rename(&crashed, &store).unwrap();

    let runtime = open(&path, &[COUNTER, COUNTER]);
    assert_eq!(count(&runtime, AgentId(1)), Some("1".into()));
    assert_eq!(
        count(&runtime, AgentId(2)),
        Some((increments + 1).to_string())
    );
}

#[test]
fn a_snapshot_remembers_the_request_ids_taken() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[COUNTER]);
    // Big enough that the partition snapshots it and trims the entry that carried it.
    let event = vec![b'x'; 64 << 10];
    runtime.send_once(RequestId(1), AgentId(1), &event).unwrap();
    amount_call(&mut runtime, AgentId(1));

    drop(runtime);
    let mut runtime = open(&path, &[COUNTER]);
    assert!(matches!(
        runtime.send_once(RequestId(1), AgentId(1), b"other"),
        Err(Error::RequestReused(RequestId(1)))
    ));
}

#[test]
fn a_snapshot_keeps_input_for_an_agent_not_added_yet() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = lone_node(&path, WORKER);
    runtime.send(AgentId(1), &vec![b'x'; 64 << 10]).unwrap();
    runtime.run().unwrap();

    drop(runtime);
    let mut runtime = open(&path, &[COUNTER]);
    amount_call(&mut runtime, AgentId(1));
}

#[test]
fn a_step_journals_its_event_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[COUNTER]);
    let before = fs::metadata(&path).unwrap().len();
    let event = vec![b'x'; 10_000];
    runtime.send(AgentId(1), &event).unwrap();
    amount_call(&mut runtime, AgentId(1));

    // G2.1 applies to the bytes the step appends, excluding file creation and the election.
    let bytes = fs::metadata(&path).unwrap().len() - before;
    let budget = event.len() + b"amount".len() + 256;
    assert!(bytes <= budget as u64, "{bytes} bytes");
}

#[test]
fn trap_fails_the_invocation_and_the_next_one_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[COUNTER]);
    runtime.send(AgentId(1), b"increment").unwrap();
    runtime.send(AgentId(1), b"increment").unwrap();
    let call = amount_call(&mut runtime, AgentId(1));

    // Not a number, so the agent traps.
    runtime.resume(&call, b"many").unwrap();
    let call = amount_call(&mut runtime, AgentId(1));
    runtime.resume(&call, b"1").unwrap();
    runtime.run().unwrap();

    assert_eq!(count(&runtime, AgentId(1)), Some("1".into()));
    drop(runtime);
    assert_eq!(
        count(&open(&path, &[COUNTER]), AgentId(1)),
        Some("1".into()),
        "the journal agrees"
    );
}

/// An agent that calls out with 8 random bytes and the time, and finishes once answered.
fn stamp() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (import "rt" "random" (func $random (param i32 i32)))
            (import "rt" "now" (func $now (result i64)))
            (import "rt" "call" (func $call (param i32 i32)))
            (memory (export "memory") 1)
            (func (export "agent_buffer") (param i32) (result i32) (i32.const 64))
            (func (export "agent_step") (result i32)
                (if (i32.load8_u (i32.const 64)) (then (return (i32.const 1))))
                (call $random (i32.const 0) (i32.const 8))
                (i64.store (i32.const 8) (call $now))
                (call $call (i32.const 0) (i32.const 16))
                (i32.const 0)))"#,
    )
    .unwrap()
}

#[test]
fn replay_gets_the_same_time_and_random_bytes() {
    let wasm = stamp();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut runtime = open(&path, &[&wasm]);
    runtime.send(AgentId(1), b"go").unwrap();
    let before = now();
    let calls = runtime.run().unwrap();
    let after = now();

    let (random, time) = calls[0].request.split_at(8);
    let time = i64::from_le_bytes(time.try_into().unwrap());
    assert_ne!(random, [0; 8]);
    assert!((before..=after).contains(&time));

    drop(runtime);
    let mut runtime = open(&path, &[&wasm]);
    assert_eq!(runtime.run().unwrap(), calls);
    runtime.resume(&calls[0], b"").unwrap();
    assert!(runtime.run().unwrap().is_empty());
}

/// Nanoseconds since the Unix epoch, as agents see time.
fn now() -> i64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    i64::try_from(since_epoch.as_nanos()).unwrap()
}

#[test]
fn endless_loop_runs_out_of_fuel_and_fails() {
    let wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func (export "agent_buffer") (param i32) (result i32) (i32.const 0))
            (func (export "agent_step") (result i32)
                (loop $forever (br $forever))
                (i32.const 1)))"#,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = open(&dir.path().join("journal"), &[&wasm]);
    runtime.send(AgentId(1), b"go").unwrap();
    runtime.send(AgentId(1), b"go").unwrap();

    assert!(runtime.run().unwrap().is_empty());
    assert!(runtime.state(AgentId(1)).unwrap().is_empty());
}

#[test]
fn message_arrives_once_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let relay = relay();
    let agents: &[&[u8]] = &[&relay, COUNTER];
    let mut runtime = open(&path, agents);
    let increment = forward(
        runtime.grant(AgentId(1), AgentId(2), TENANT).unwrap(),
        b"increment",
    );
    runtime.send(AgentId(1), &increment).unwrap();
    runtime.send(AgentId(1), &increment).unwrap();

    let mut calls = vec![amount_call(&mut runtime, AgentId(2))];
    while !calls.is_empty() {
        // Crash while the counter waits with a message still queued.
        drop(runtime);
        runtime = open(&path, agents);
        assert_eq!(runtime.run().unwrap(), calls);
        runtime.resume(&calls[0], b"1").unwrap();
        calls = runtime.run().unwrap();
    }
    drop(runtime);
    assert_eq!(count(&open(&path, agents), AgentId(2)), Some("2".into()));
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
fn a_template_larger_than_a_pipe_holds_runs() {
    let mut counter = COUNTER.to_vec();
    // A custom section, which changes nothing the module does.
    let mut section = vec![7];
    section.extend(b"padding");
    section.resize(1 << 20, 0);
    counter.push(0);
    let mut len = section.len();
    while len >= 0x80 {
        counter.push(u8::try_from(len & 0x7f).unwrap() | 0x80);
        len >>= 7;
    }
    counter.push(u8::try_from(len).unwrap());
    counter.extend(section);

    let dir = tempfile::tempdir().unwrap();
    let mut runtime = open(&dir.path().join("journal"), &[&counter]);
    runtime.send(AgentId(1), b"increment").unwrap();
    let call = amount_call(&mut runtime, AgentId(1));
    runtime.resume(&call, b"1").unwrap();
    runtime.run().unwrap();
    assert_eq!(count(&runtime, AgentId(1)), Some("1".into()));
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
