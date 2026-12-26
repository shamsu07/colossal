//! What the core and the store cost together, on this machine's disk and without a network.
//!
//! `cargo test --release -p colossal-store --test cost -- --ignored --nocapture --test-threads 1`

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

mod node;
mod turn;

use std::path::Path;
use std::process;
use std::time::Instant;

use colossal_core::testing::scripts::{CODE, ROOM, groundwork, name, to};
use colossal_core::{
    AgentRef, Command, Effect, Limits, NewAgent, Record, RecordNumber, find_agent,
};
use colossal_store::{Log, Received, Store};

use crate::node::{MEMORY, Node, Spent, request, step};

/// Makes boundaries three deep, and agents that have done their first turn and sleep.
pub(crate) fn make_agents(node: &mut Node, agents: u64) -> Vec<AgentRef> {
    for (nonce, command) in (u64::MAX - 100..).zip(groundwork(Limits::NONE)) {
        let request = request(node.time, nonce);
        node.accept(&Record::Outside { request, command });
    }
    let mut all = Vec::new();
    for agent in 0..agents {
        let new = NewAgent {
            name: name(agent),
            code: CODE,
            text: b"wake up".to_vec(),
        };
        let request = request(node.time, agent);
        let command = Command::MakeAgent {
            boundary: ROOM,
            new,
        };
        node.accept(&Record::Outside { request, command });
        let agent = find_agent(node.store.rows(), ROOM, &name(agent)).unwrap();
        let agent = agent.expect("it was just made");
        step(node, agent, vec![]);
        all.push(agent);
    }
    all
}

/// A message to the agent that was made as the `agent`th, from 0.
pub(crate) fn message(node: &mut Node, agent: u64, nonce: u64) {
    let request = request(node.time, nonce);
    let command = to(ROOM, agent, vec![b'm'; 100]);
    node.accept(&Record::Outside { request, command });
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn messages_and_steps() {
    let agents = 100_000;
    let directory = tempfile::tempdir().unwrap();
    let mut node = Node::open(directory.path(), 0);
    let start = Instant::now();
    let all = make_agents(&mut node, agents);
    node.report("agents made, with a step each", agents, start.elapsed());

    let count = 1_000_000;
    let pick = |number| number * 7_919 % agents;
    let picked = |number| all[usize::try_from(pick(number)).unwrap()];
    let start = Instant::now();
    for number in 0..count {
        message(&mut node, pick(number), agents + number);
        // A step takes a while, and other agents get messages meanwhile.
        if let Some(number) = number.checked_sub(1_000) {
            step(&mut node, picked(number), vec![]);
        }
    }
    node.report("messages, with a step for each", count, start.elapsed());
    for number in count - 1_000..count {
        step(&mut node, picked(number), vec![]);
    }
    node.spent = Spent::default();

    let start = Instant::now();
    for number in 0..count {
        message(&mut node, pick(number), agents + count + number);
    }
    node.report("messages alone", count, start.elapsed());

    let start = Instant::now();
    for agent in &all {
        let value = Effect::Set {
            name: "notes".into(),
            value: vec![b'v'; 1_000],
        };
        step(&mut node, *agent, vec![value]);
    }
    node.report("steps, each with ten messages", agents, start.elapsed());
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn a_million_sleeping_agents() {
    let agents = 1_000_000;
    let directory = tempfile::tempdir().unwrap();
    let mut node = Node::open(directory.path(), 0);
    make_agents(&mut node, agents);
    node.spent = Spent::default();
    // The requests are forgotten after an hour.
    node.time.0 += 2 * 3_600_000;
    let start = Instant::now();
    while node.accept(&Record::Tick).is_empty() {
        if colossal_core::tasks(node.store.rows()).next().is_none() {
            break;
        }
    }
    node.report("requests forgotten", agents, start.elapsed());
    let log = Log {
        id: 1,
        trimmed: RecordNumber(0),
        last: RecordNumber(node.number),
    };
    let on_disk = |directory: &Path| {
        let bytes = std::fs::metadata(directory.join("state.redb"))
            .unwrap()
            .len();
        bytes / agents
    };
    println!(
        "{agents} agents: {} bytes of file each",
        on_disk(directory.path())
    );

    let copied = tempfile::tempdir().unwrap();
    let mut to = Store::open(copied.path(), log, MEMORY).unwrap();
    let start = Instant::now();
    let mut incoming = to.receive().unwrap();
    let mut sent = 0;
    for piece in node.store.copy().unwrap() {
        let piece = piece.unwrap();
        sent += piece.len();
        match incoming.take(&piece).unwrap() {
            Received::Part(rest) => incoming = *rest,
            Received::Whole(whole) => {
                to.replace(whole).unwrap();
                break;
            }
        }
    }
    let took = start.elapsed();
    println!(
        "copied in {took:?}, {} bytes sent and {} of file each",
        sent / 1_000_000,
        on_disk(copied.path())
    );
    drop((node, to));
    for how in ["after it was closed", "after a crash"] {
        println!(
            "opened {how}: {}",
            open_elsewhere(directory.path(), log.last)
        );
    }
}

/// Opens the state in a process of its own, which ends without closing it.
fn open_elsewhere(directory: &Path, last: RecordNumber) -> String {
    let output = process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "opened", "--nocapture"])
        .env("COLOSSAL_STATE", directory)
        .env("COLOSSAL_LAST", last.0.to_string())
        .output()
        .unwrap();
    let output = String::from_utf8(output.stdout).unwrap();
    let line = output.lines().find(|line| line.contains("KB"));
    line.unwrap().to_owned()
}

#[test]
#[ignore = "a part of a_million_sleeping_agents"]
fn opened() {
    let Ok(directory) = std::env::var("COLOSSAL_STATE") else {
        return;
    };
    let last = std::env::var("COLOSSAL_LAST").unwrap().parse().unwrap();
    let before = resident();
    let start = Instant::now();
    let node = Node::open(Path::new(&directory), last);
    let took = start.elapsed();
    let agent = find_agent(node.store.rows(), ROOM, &name(5));
    assert!(agent.unwrap().is_some());
    println!("{took:?}, {} KB of memory more", resident() - before);
    std::process::exit(0);
}

/// The kilobytes of memory that this process has.
fn resident() -> u64 {
    let id = std::process::id().to_string();
    let output = process::Command::new("ps")
        .args(["-o", "rss=", "-p", &id])
        .output();
    let output = String::from_utf8(output.unwrap().stdout).unwrap();
    output.trim().parse().unwrap()
}
