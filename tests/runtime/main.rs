//! The runtime through its public API, with agents running in real worker processes.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod admission;
mod auth;
mod calls;
mod cli;
mod cluster;
mod gateway;
mod invocations;
mod isolation;
mod load;
mod maintenance;
mod network;
mod partitions;
mod previews;
mod processes;
mod recovery;
mod replay;
mod simulation;

use std::collections::BTreeMap;
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};

use colossal::{
    AgentId, Call, Error, Handle, Letter, Mail, Partition, Receipt, RequestId, Runtime, Template,
    TenantId, Workers, replay,
};

/// Built by `build.rs`.
const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));
const COLOSSAL: &str = env!("CARGO_BIN_EXE_colossal");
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

/// An agent in the other of two partitions from `agent`.
fn elsewhere(agent: AgentId) -> AgentId {
    (2..100)
        .map(AgentId)
        .find(|&id| !Partition::of(agent, 1).holds(id))
        .expect("about half of all ids are elsewhere")
}

/// An event that has the relay send `message` through `handle`.
fn forward(handle: Handle, message: &[u8]) -> Vec<u8> {
    [&handle.0.to_le_bytes(), message].concat()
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

/// An agent that adds each input to a conversation, which it sends out whole each time, and
/// finishes with the twelfth, when it counts the conversation's bytes as a run of x's at `said`.
fn conversation() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (import "rt" "call" (func $call (param i32 i32)))
            (import "rt" "kv_put" (func $put (param i32 i32 i32 i32)))
            (memory (export "memory") 48)
            (data (i32.const 0) "said")
            (global $len (mut i32) (i32.const 0))
            (global $said (mut i32) (i32.const 0))
            (global $inputs (mut i32) (i32.const 0))
            (func (export "agent_buffer") (param $len i32) (result i32)
                (global.set $len (i32.sub (local.get $len) (i32.const 1)))
                (i32.const 15))
            (func (export "agent_step") (result i32)
                (memory.copy (i32.add (i32.const 0x100000) (global.get $said))
                    (i32.const 16) (global.get $len))
                (global.set $said (i32.add (global.get $said) (global.get $len)))
                (global.set $inputs (i32.add (global.get $inputs) (i32.const 1)))
                (if (i32.eq (global.get $inputs) (i32.const 12))
                    (then
                        (memory.fill (i32.const 0x100000) (i32.const 120) (global.get $said))
                        (call $put (i32.const 0) (i32.const 4)
                            (i32.const 0x100000) (global.get $said))
                        (return (i32.const 1))))
                (call $call (i32.const 0x100000) (global.get $said))
                (i32.const 0)))"#,
    )
    .unwrap()
}

/// An agent that calls out once, and keeps what comes of it at `told`: the input's tag, as a
/// letter from A on, then its payload.
fn asker() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (import "rt" "call" (func $call (param i32 i32)))
            (import "rt" "kv_put" (func $put (param i32 i32 i32 i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "told")
            (global $len (mut i32) (i32.const 0))
            (func (export "agent_buffer") (param $len i32) (result i32)
                (global.set $len (local.get $len))
                (i32.const 16))
            (func (export "agent_step") (result i32)
                (if (i32.eqz (i32.load8_u (i32.const 16)))
                    (then
                        (call $call (i32.const 0) (i32.const 4))
                        (return (i32.const 0))))
                (i32.store8 (i32.const 16)
                    (i32.add (i32.const 65) (i32.load8_u (i32.const 16))))
                (call $put (i32.const 0) (i32.const 4) (i32.const 16) (global.get $len))
                (i32.const 1)))"#,
    )
    .unwrap()
}
