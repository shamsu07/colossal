//! Calls to a provider that would act on a repeat, and an operator settling those whose answers are
//! lost with `colossal calls`.

use std::net::Shutdown;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use colossal::Client;

use super::gateway::api;
use super::processes::{Nodes, node_list};
use super::*;

/// Runs `colossal calls` with the certificate of `identity`.
fn calls(nodes: &Nodes, identity: &str, args: &[&str]) -> Output {
    Command::new(COLOSSAL)
        .args(["calls", "0", &node_list(&nodes.cluster), "--tls"])
        .arg(nodes.dir.path().join(identity))
        .args(args)
        .output()
        .unwrap()
}

/// What `colossal calls` prints for the operator.
fn printed(nodes: &Nodes, args: &[&str]) -> String {
    let output = calls(nodes, "operator", args);
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// Waits until `agent` has a call with `status`, and returns the call's id.
fn wait_for_call(nodes: &Nodes, agent: &str, status: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let list = printed(nodes, &["list"]);
        let rows = list
            .lines()
            .map(|line| line.split('\t').collect::<Vec<_>>());
        for row in rows {
            if row[0] == agent && row[4] == status {
                assert_eq!((row[1], row[5]), ("1", "amount"));
                return row[2].to_owned();
            }
        }
        assert!(Instant::now() < deadline, "{list}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_state(client: &mut Client, agent: AgentId, key: &str, value: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let state = client.state(agent).unwrap();
        if state.get(key).is_some_and(|found| found.contains(value)) {
            return;
        }
        assert!(Instant::now() < deadline, "{state:?}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn a_call_whose_answer_is_lost_goes_out_once_and_waits_for_an_operator() {
    // It acts on every call, then hangs up.
    let acted = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&acted);
    let url = api(move |_, stream| {
        count.fetch_add(1, Ordering::Relaxed);
        stream.shutdown(Shutdown::Both).unwrap();
    });
    // Agent 2 is another tenant's than the operator.
    let (one, two, three) = (AgentId(1), AgentId(2), AgentId(3));
    let agents = [one, two, three].map(|id| (id, COUNTER));
    let mut nodes = Nodes::prepare(0, &agents, 2, true);
    let endpoints = [1, 2].map(|tenant| format!("{tenant}\tamount\t{url}\tnone\n"));
    nodes.endpoints("--once-endpoints", &endpoints.concat());
    let mut nodes = nodes.started();
    let client = |name| {
        let identity = nodes.dir.path().join(name);
        Client::with_tls(nodes.cluster.clone(), &identity).unwrap()
    };
    client("other").send(two, b"increment").unwrap();
    let mut client = client("first");
    client.send(one, b"increment").unwrap();
    client.send(three, b"increment").unwrap();

    let call = wait_for_call(&nodes, "1", "held");
    let shown = printed(&nodes, &["show", "1"]);
    assert!(shown.contains(&call) && shown.contains("held"), "{shown}");
    let denied = calls(&nodes, "first", &["list"]);
    assert!(!denied.status.success() && denied.stdout.is_empty());

    let reply = nodes.dir.path().join("reply");
    fs::write(&reply, "3").unwrap();
    let happened = ["--happened", reply.to_str().unwrap()];
    let settle = |agent, call: &str, outcome: [&str; 2]| {
        let output = calls(
            &nodes,
            "operator",
            &["settle", agent, call, outcome[0], outcome[1]],
        );
        output.status.success()
    };
    let other = wait_for_call(&nodes, "3", "held");
    assert!(!settle("1", &other, happened), "settled another call");
    assert!(settle("1", &call, happened));
    assert!(!settle("1", &call, happened), "settled twice");
    let outcome = ["--did-not-happen", "no such order"];
    assert!(settle("3", &other, outcome));
    wait_for_state(&mut client, one, "count", "3");
    wait_for_state(&mut client, three, "rt.failed", "failed");
    assert_eq!(acted.load(Ordering::Relaxed), 3);
    assert_eq!(printed(&nodes, &["list"]).lines().count(), 1);

    // No node sends a call again that another may have sent.
    client.send(one, b"increment").unwrap();
    wait_for_call(&nodes, "1", "held");
    for id in 1..=3 {
        nodes.kill(id);
    }
    for id in 1..=3 {
        nodes.restart(id);
    }
    let call = wait_for_call(&nodes, "1", "sending");
    let early = ["settle", "1", &call, "--did-not-happen", "too early"];
    let early = calls(&nodes, "operator", &early);
    let error = String::from_utf8(early.stderr).unwrap();
    let expected = "error: the cluster refused: a node may still be making the call\n";
    assert_eq!(error, expected);
    assert_eq!(acted.load(Ordering::Relaxed), 4);

    nodes.kill(1);
    let replay = Command::new(COLOSSAL)
        .arg("replay")
        .arg(nodes.data(1).join("journal"))
        .arg("0")
        .args(nodes.agents())
        .output()
        .unwrap();
    let report = String::from_utf8(replay.stdout).unwrap();
    for settled in [
        "operator 20 settled call",
        "happened, with a 1-byte reply",
        "did not happen: no such order",
    ] {
        assert!(report.contains(settled), "{report}");
    }
}
