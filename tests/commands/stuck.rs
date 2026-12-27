//! What needs a person, and agents that someone stops.

use serde_json::Value;

use crate::home::{Home, change};
use crate::providers::Providers;
use crate::terminal::Terminal;

#[test]
fn a_question_is_found_and_answered() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    assert_eq!(home.run("stuck").good(), "Nothing waits for a person.\n");
    home.run("send anna \"ask How many boxes?\" --program assistant --wait 0")
        .good();
    let stuck = home.run_until("stuck", "How many boxes?");
    assert!(stuck.starts_with("anna asks"), "{stuck}");
    let why = home.run("why anna").good();
    assert!(why.contains("How many boxes?"), "{why}");
    let question = home.proposed("answer");
    assert!(
        why.contains(&format!("colossal answer {question} TEXT")),
        "{why}"
    );
    home.run(&format!("answer {question} \"Two or three.\""))
        .good();
    home.run_until("agent anna", "Two or three.");
    let failure = home.run(&format!("answer {question} Four.")).bad(5);
    assert!(failure.contains("colossal stuck"), "{failure}");
}

#[test]
fn a_call_of_which_nobody_knows_is_settled() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    let book = "send anna book --program assistant --wait 0";
    home.run(book).good();
    drop(providers.next_call());
    let call = home.proposed("settle");
    let failure = home.run(&format!("settle {call}")).bad(2);
    assert!(failure.contains("--happened yes"), "{failure}");
    let failure = home.run(&format!("settle {call} --happened yes")).bad(2);
    assert!(failure.contains("--cost"), "{failure}");
    let settle = format!("settle {call} --happened yes --cost 0.01 --answer \"table 4\"");
    home.run(&settle).good();
    home.run_until("agent anna", "table 4");
    let spent = home.run("agent anna --json").json()["spent"]["all"].clone();
    assert_eq!(spent, "0.01");
}

#[test]
fn nobody_agrees_to_a_call_that_they_did_not_see() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    change(
        &home.path("shop.toml"),
        "[tools.bookings]",
        "[tools.bookings]\nask_first = true",
    );
    let applied = home.run("apply shop.toml --yes").good();
    assert!(
        applied.contains("Everything is as the file says."),
        "{applied}"
    );
    let book = "send anna book --program assistant --wait 0";
    home.run(book).good();
    let call = home.proposed("agree");
    let failure = home.run(&format!("agree {call}")).bad(2);
    assert!(failure.contains("--request HASH"), "{failure}");

    let mut terminal = Terminal::new(&home, &format!("agree {call}"));
    let shown = terminal.read_until("May it go out? [y/N] ");
    for part in [
        "anna wants to call bookings for $0.0125",
        "/v1/book",
        r#"{"table": 4}"#,
    ] {
        assert!(shown.contains(part), "{shown}");
    }
    terminal.type_line("no");
    assert_eq!(terminal.end().0, 1);
    let mut terminal = Terminal::new(&home, &format!("agree {call}"));
    terminal.read_until("[y/N] ");
    terminal.type_line("y");
    assert_eq!(terminal.end().0, 0);
    providers.next_call().answer("booked");
    home.run_until("agent anna", "booked");

    // A script names what it saw, and any other hash is refused.
    home.run(book).good();
    let call = home.proposed("agree");
    let other = "0".repeat(64);
    let failure = home.run(&format!("agree {call} --request {other}")).bad(6);
    assert!(failure.contains("colossal stuck"), "{failure}");
    let stuck: Value = home.run("stuck --json").json();
    let request = stuck["items"][0]["request"].as_str().unwrap();
    home.run(&format!("agree {call} --request {request}"))
        .good();
    providers.next_call().answer("again");
    home.run_until("agent anna", "again");

    home.run(book).good();
    let call = home.proposed("refuse");
    home.run(&format!("refuse {call}")).good();
    home.run_until("stuck", "Nothing waits");
}

#[test]
fn an_agent_is_held_and_ended() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    home.run("send anna \"make ben\" --program assistant")
        .good();
    home.run("hold anna").good();
    home.run("send anna hello --wait 0").good();
    let stuck = home.run("stuck").good();
    assert!(
        stuck.contains("anna is held by a person.\n  colossal resume anna"),
        "{stuck}"
    );
    let agents = home.run("agents").good();
    let line = agents
        .lines()
        .find(|line| line.starts_with("anna "))
        .unwrap();
    let words: Vec<_> = line.split_whitespace().collect();
    assert_eq!(
        words[..5],
        ["anna", "held", "assistant", "1", "1"],
        "{agents}"
    );
    home.run("resume anna").good();
    home.run_until("agent anna", "you said: hello");

    let failure = home.run("end anna").bad(2);
    assert!(failure.contains("--yes"), "{failure}");
    let mut terminal = Terminal::new(&home, "end anna");
    terminal.read_until("anna ends with its helper");
    terminal.type_line("");
    assert_eq!(terminal.end().0, 1);
    home.run("agent anna").good();
    home.run("end anna --yes").good();
    let agents = home.run("agents").good();
    assert!(!agents.contains("anna  "), "{agents}");
}
