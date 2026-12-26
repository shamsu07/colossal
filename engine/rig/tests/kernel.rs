//! The rig's agents in the kernel. The rig is a program of its own here, since it also plays the
//! workers.

use std::process::Command;

/// Each has turns that end after a few calls, since every step runs the whole turn again.
const AGENTS: [&str; 9] = [
    "ai-sdk",
    "anthropic",
    "langgraph",
    "openai",
    "budget",
    "deep-research",
    "research-bot",
    "react-agent",
    "book-flight",
];

#[test]
fn agents_do_the_same_whatever_becomes_of_their_workers() {
    let mut rig = Command::new(env!("CARGO_BIN_EXE_rig"));
    let output = rig.args(["kernel", "2", "10"]).args(AGENTS).output();
    let output = output.expect("the rig can be started");
    let said = String::from_utf8_lossy(&output.stdout);
    let complaint = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}{complaint}");
    for agent in AGENTS {
        let line = said.lines().find(|line| line.starts_with(agent));
        let columns: Vec<_> = line.expect("a line each").split(", ").collect();
        let [_, turns, _, calls, failed, kills] = columns[..] else {
            panic!("{said}");
        };
        assert_eq!((turns, failed), ("2", "0"), "{said}");
        assert!(calls != "0" && kills != "0", "{said}");
    }
}
