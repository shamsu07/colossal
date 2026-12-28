//! What agents and strangers wrote, on the terminal of someone who has to trust what is there.

use std::fs;

use serde_json::json;

use crate::home::{Home, Outcome, change};
use crate::providers::Providers;

/// Goes up a line and empties it, in both ways to write that, and turns the line around.
const ORDERS: &str = "\x1b[1A\x1b[2K\u{9b}1A\u{202e}";
/// What only we say.
const FORGED: &str = "colossal agree 1-1-1-1-0-1";

/// All that a command shows, which has none of these orders.
fn harmless(outcome: Outcome) -> String {
    let Outcome { out, error, .. } = outcome;
    let all = out + &error;
    let is_order = |c: char| c.is_control() && c != '\n' || c == '\u{202e}';
    assert!(!all.contains(is_order), "{all:?}");
    all
}

/// Three programs that each do one thing: ask, reply and fail. The kernel takes neither an address nor
/// a header with orders in it.
fn write_programs(home: &Home, providers: &Providers) {
    let text = format!("{ORDERS}\n  {FORGED}\n{FORGED}");
    let effects = json!([
        {"call": {
            "tag": "a", "method": "POST", "url": format!("{}book", providers.bookings()),
            "headers": [["x-note", FORGED]], "body": text,
        }},
        {"ask": {"tag": "b", "question": text, "room": 9, "deadline": 9_999_999_999_999_u64}},
    ]);
    for (name, program) in [
        ("asks", json!({"status": "open", "effects": effects})),
        (
            "says",
            json!({"status": "done", "result": text, "effects": []}),
        ),
        (
            "fails",
            json!({"status": "failed", "reason": text, "effects": []}),
        ),
    ] {
        let file = format!("{name}.js");
        fs::write(home.path(&file), program.to_string()).unwrap();
        home.run(&format!("deploy {file}")).good();
    }
}

#[test]
fn what_agents_wrote_gives_a_terminal_no_orders() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    let asks_first = "[tools.bookings]\nask_first = true";
    change(&home.path("shop.toml"), "[tools.bookings]", asks_first);
    home.run("apply shop.toml --yes").good();
    write_programs(&home, &providers);

    let run = |words: &[&str]| harmless(Outcome::of(&mut home.colossal(words)));
    let [asks, says, fails] = ["asks", "says", "fails"].map(|program| {
        let name = format!("{program}{ORDERS}\n{FORGED}");
        run(&["send", &name, "hello", "--program", program, "--wait", "0"]);
        name
    });
    let stuck = home.run_until("stuck", "x-note");
    assert!(stuck.contains("    \u{fffd}[1A\u{fffd}[2K"), "{stuck}");
    for (words, part) in [
        (&["send", &fails, "hello"][..], "failed:\n    "),
        (&["send", &fails, "hello", "--json"], "threw"),
        (&["stuck"], "asks, and gives up"),
        (&["stuck", "--json"], "x-note"),
        (&["agents"], "says"),
        (&["agents", "--json"], "says"),
        (&["agent", &asks], "waits for"),
        (&["agent", &fails], "failed"),
        (&["why", &asks], "answer"),
        (&["why", &fails], "failed:\n    "),
    ] {
        let shown = run(words);
        assert!(shown.contains(part), "{words:?}: {shown}");
        // What isn't ours is in the middle of a line, or further right than what is.
        for line in shown.lines().filter(|line| line.contains(FORGED)) {
            let is_aside = line.starts_with("    ") || !line.trim_start().starts_with(FORGED);
            assert!(is_aside, "{shown}");
        }
    }
    let reply = run(&["send", &says, "hello"]);
    assert_eq!(reply.matches(FORGED).count(), 2, "{reply}");
}

#[test]
fn a_command_that_is_suggested_does_only_that_whatever_the_name_is() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    for name in ["x; touch stolen", "it's $(touch stolen)", "--in", "-x"] {
        let send = ["send", "--program", "assistant", "--", name, "hello"];
        Outcome::of(&mut home.colossal(&send)).good();
        Outcome::of(&mut home.colossal(&["hold", "--", name])).good();
        let stuck = home.run_until("stuck", "colossal resume");
        let resume = stuck.lines().find(|line| line.contains("colossal resume"));
        let resume = resume.unwrap().trim();
        let why = Outcome::of(&mut home.colossal(&["why", "--", name])).good();
        assert!(why.lines().any(|line| line.trim() == resume), "{why}");
        // Someone copies it into their shell.
        let mut shell = home.shell(resume);
        Outcome::of(&mut shell).good();
        home.run_until("stuck", "Nothing waits");
    }
    assert!(!home.path("stolen").exists());
}

#[test]
fn a_long_question_says_that_it_goes_on() {
    let providers = Providers::new();
    let home = Home::with_shop(&providers);
    let question = "How many boxes? ".repeat(300);
    home.run(&format!(
        "send anna \"ask {question}\" --program assistant --wait 0"
    ))
    .good();
    let stuck = home.run_until("stuck", &question);
    assert!(!stuck.contains("It goes on"), "{stuck}");
    let why = home.run("why anna").good();
    assert!(why.contains("\n    How many boxes?"), "{why}");
    assert!(
        why.contains("…\n  It goes on. `colossal stuck` shows all of it."),
        "{why}"
    );
}
