//! What isolates agents: capabilities between them, and worker and gateway processes around
//! them.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::process::Command;

use super::*;

#[test]
fn an_agent_reaches_only_agents_it_holds_a_capability_for() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let relay = relay();
    let agents: &[&[u8]] = &[&relay, COUNTER, COUNTER];
    let mut runtime = open(&path, agents);
    let granted = runtime.grant(AgentId(1), AgentId(2), TENANT).unwrap();
    runtime
        .send(AgentId(1), &forward(granted, b"increment"))
        .unwrap();
    // Agent 3's id, used as if it were a handle.
    runtime
        .send(AgentId(1), &forward(Handle(3), b"increment"))
        .unwrap();

    let calls = runtime.run().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].agent, AgentId(2));
    drop(runtime);
    assert_eq!(
        open(&path, agents).run().unwrap(),
        calls,
        "the journal holds no message for agent 3"
    );
}

/// What a worker prints once it has locked itself down.
const READY: &str = r"printf '\000\000\000\000\000\000\000\000'";

/// A stand-in for the worker program, or for the gateway's, which runs `script`.
pub(super) fn fake_worker(dir: &Path, script: &str) -> String {
    let program = dir.join("worker");
    fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    program.to_str().unwrap().into()
}

#[test]
fn repeated_worker_faults_preserve_the_accepted_input() {
    let too_long = r"\377".repeat(8);
    for script in [
        format!("{READY}; exit"),
        format!("{READY}; printf '{too_long}'; exec cat >/dev/null"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut runtime = lone_node(&path, &fake_worker(dir.path(), &script));
        runtime
            .add(AgentId(1), TENANT, &Template::new(COUNTER))
            .unwrap();
        runtime.send(AgentId(1), b"increment").unwrap();
        runtime.propose().unwrap();
        assert!(
            matches!(
                runtime.run(),
                Err(Error::Worker {
                    agent: AgentId(1),
                    ..
                })
            ),
            "{script}"
        );
        assert!(!runtime.is_serving());
        assert!(matches!(runtime.run(), Err(Error::Stopped)));
        assert!(matches!(runtime.take_jobs(), Err(Error::Stopped)));
        assert!(matches!(
            runtime.send(AgentId(1), b"again"),
            Err(Error::Stopped)
        ));
        assert!(matches!(runtime.state(AgentId(1)), Err(Error::Stopped)));
        assert!(runtime.take_messages().is_empty());
        assert!(runtime.take_mail().is_empty());
        drop(runtime);
        let mut runtime = open(&path, &[COUNTER]);
        let call = amount_call(&mut runtime, AgentId(1));
        runtime.resume(&call, b"1").unwrap();
        assert!(runtime.run().unwrap().is_empty());
        assert_eq!(count(&runtime, AgentId(1)).as_deref(), Some("1"));
    }
}

#[test]
fn a_fresh_worker_retries_the_same_step_after_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let script = format!(
        r#"if test -f "$0.started"; then exec "{WORKER}"; fi
           : > "$0.started"
           {READY}
           exit"#,
    );
    let mut runtime = lone_node(
        &dir.path().join("journal"),
        &fake_worker(dir.path(), &script),
    );
    runtime
        .add(AgentId(1), TENANT, &Template::new(COUNTER))
        .unwrap();
    runtime.send(AgentId(1), b"increment").unwrap();
    let call = amount_call(&mut runtime, AgentId(1));
    runtime.resume(&call, b"5").unwrap();
    assert!(runtime.run().unwrap().is_empty());
    assert_eq!(count(&runtime, AgentId(1)).as_deref(), Some("5"));
}

#[test]
fn a_worker_that_cannot_lock_down_stops_the_node() {
    let dir = tempfile::tempdir().unwrap();
    let worker = fake_worker(dir.path(), r"printf '\000'; exec cat");
    let mut runtime = lone_node(&dir.path().join("journal"), &worker);
    runtime
        .add(AgentId(1), TENANT, &Template::new(COUNTER))
        .unwrap();
    runtime.send(AgentId(1), b"increment").unwrap();

    assert!(matches!(runtime.run(), Err(Error::Io(_))));
    assert!(matches!(runtime.run(), Err(Error::Stopped)));
}

#[test]
fn an_agent_that_breaks_out_of_wasm_reaches_neither_the_journal_nor_the_network() {
    drill(&[]);
}

#[test]
fn a_gateway_reaches_neither_the_journal_nor_the_hosts_unix_sockets() {
    drill(&["gateway"]);
}

/// Runs the drill as a step or a call would run: locked down, with nothing in its environment, and
/// with a journal, a TCP listener and a Unix socket to aim at.
fn drill(sandbox: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("journal");
    let _node = lone_node(&journal, WORKER);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let _socket = UnixListener::bind(journal.with_extension("socket")).unwrap();

    let drill = Command::new(WORKER)
        .arg("drill")
        .args(sandbox)
        .arg(&journal)
        .arg(listener.local_addr().unwrap().to_string())
        .env_clear()
        .output()
        .unwrap();
    assert!(
        drill.status.success(),
        "{}{}",
        String::from_utf8_lossy(&drill.stdout),
        String::from_utf8_lossy(&drill.stderr)
    );
}

#[test]
fn a_staged_write_is_visible_before_and_after_a_wait() {
    let dir = tempfile::tempdir().unwrap();
    let id = AgentId(1);
    let wasm = wat::parse_str(
        r#"(module
        (import "rt" "kv_get" (func $get (param i32 i32 i32 i32) (result i32)))
        (import "rt" "kv_put" (func $put (param i32 i32 i32 i32)))
        (import "rt" "call" (func $call (param i32 i32)))
        (memory (export "memory") 1)
        (data (i32.const 0) "kXabamount")
        (func (export "agent_buffer") (param i32) (result i32) (i32.const 32))
        (func $observe (param $key i32)
            (i32.store8 (i32.const 16) (i32.const 63))
            (drop (call $get (i32.const 0) (i32.const 1) (i32.const 16) (i32.const 1)))
            (call $put (local.get $key) (i32.const 1) (i32.const 16) (i32.const 1)))
        (func (export "agent_step") (result i32)
            (if (i32.eqz (i32.load8_u (i32.const 32))) (then
                (call $put (i32.const 0) (i32.const 1) (i32.const 1) (i32.const 1))
                (call $observe (i32.const 2))
                (call $call (i32.const 4) (i32.const 6))
                (return (i32.const 0))))
            (call $observe (i32.const 3))
            (i32.const 1)))"#,
    )
    .unwrap();
    let mut runtime = open(&dir.path().join("journal"), &[&wasm]);
    runtime.send(id, b"go").unwrap();
    let call = amount_call(&mut runtime, id);
    assert!(runtime.state(id).unwrap().is_empty());
    runtime.resume(&call, b"1").unwrap();
    runtime.run().unwrap();
    let values = runtime.state(id).unwrap();
    assert_eq!(values["k"], "X");
    assert_eq!((&values["a"][..], &values["b"][..]), ("X", "X"));
}
