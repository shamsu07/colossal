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

/// A stand-in for the worker program, which runs `script`.
fn fake_worker(dir: &Path, script: &str) -> String {
    let program = dir.join("worker");
    fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    program.to_str().unwrap().into()
}

#[test]
fn a_worker_that_dies_or_lies_fails_only_its_step() {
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
        assert!(runtime.run().unwrap().is_empty(), "{script}");
        runtime.send(AgentId(1), b"increment").unwrap();
        assert!(
            runtime.run().unwrap().is_empty(),
            "a new worker ran the next step"
        );

        drop(runtime);
        let mut runtime = open(&path, &[COUNTER]);
        assert!(
            runtime.run().unwrap().is_empty(),
            "the journal holds both steps as failed, as if the agent trapped"
        );
        assert!(runtime.state(AgentId(1)).unwrap().is_empty());
    }
}

#[test]
fn a_worker_that_cannot_lock_down_stops_the_node() {
    let dir = tempfile::tempdir().unwrap();
    let worker = fake_worker(dir.path(), "exit 1");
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
