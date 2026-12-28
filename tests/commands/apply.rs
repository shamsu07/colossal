//! Files that say what a boundary is to have.

use std::fs;

use serde_json::json;

use crate::home::{Home, Outcome, change, words};
use crate::terminal::Terminal;

const PROGRAM: &str = r#"{"status":"done","result":"hi","effects":[]}"#;

const SHOP: &str = r#"
[limits]
month = "500"
all = "900"
agents = 50
bytes = 2000000
steps = 100

[keys]
crm = "CRM_KEY"

[tools.crm]
address = "https://crm.example/v1/"
key = { name = "crm", header = "x-api-key" }
price = { each = "0.01" }

[people]
web = ["write"]

[boundaries.support]
limits = { day = "50" }
hand = ["crm"]
programs = { assistant = "assistant.js" }
"#;

fn shop() -> Home {
    let mut home = Home::new();
    home.init("shop");
    home.serve("shop");
    fs::write(home.path("assistant.js"), PROGRAM).unwrap();
    fs::write(home.path("shop.toml"), SHOP).unwrap();
    home
}

fn with_key(home: &Home, line: &str) -> Outcome {
    let mut command = home.colossal(&words(line));
    Outcome::of(command.env("CRM_KEY", "the-key-of-the-crm"))
}

#[test]
fn a_file_that_is_applied_again_changes_only_what_is_new() {
    let home = shop();
    let applied = with_key(&home, "apply shop.toml --yes --json").json();
    let key = applied["keys"]["web"].as_str().unwrap();
    assert!(key.starts_with("colossal_0_"), "{applied}");
    assert_eq!(
        home.run("send anna hello --in support --program assistant")
            .good(),
        "hi\n"
    );

    let again = home.run("apply shop.toml --dry-run --json").json();
    assert_eq!(again["changes"], json!([]));
    fs::write(home.path("assistant.js"), PROGRAM.replace("hi", "hello")).unwrap();
    let again = home.run("apply shop.toml --dry-run --json").json();
    let what = "a new version of the program assistant, from assistant.js";
    assert_eq!(again["changes"], json!([{"in": "support", "what": what}]));

    // Nobody's rights change without a word.
    change(
        &home.path("shop.toml"),
        "[\"write\"]",
        "[\"write\", \"rule\"]",
    );
    let failure = home.run("apply shop.toml --yes").bad(6);
    assert!(failure.contains("web may write there"), "{failure}");

    // What the file leaves out stays, and so does a limit.
    let left = "[limits]\nday = \"20\"\n\n[tools.crm]\naddress = \"https://crm.example/v2/\"\nprice = { each = \"0.01\" }\n";
    fs::write(home.path("shop.toml"), left).unwrap();
    let plan = home.run("apply shop.toml --dry-run").good();
    for part in [
        "limits: $20.00 a day, $500.00 a month, $900.00 in all, 50 agents, 2.0 MB kept, 100 steps a second \
         (before: $500.00 a month, $900.00 in all, 50 agents, 2.0 MB kept, 100 steps a second)",
        r#"the tool crm: address from "https://crm.example/v1/" to "https://crm.example/v2/""#,
        "so they stay as they are: person first, person web, boundary support.",
    ] {
        assert!(plan.contains(part), "{plan}");
    }
    home.run("apply shop.toml --yes").good();
    let plan = home.run("apply shop.toml").good();
    assert!(
        plan.starts_with("Everything is as the file says."),
        "{plan}"
    );
    assert_eq!(home.run("send anna hello --in support").good(), "hi\n");
}

#[test]
fn nothing_is_changed_before_everything_is_there() {
    let home = shop();
    let failure = home.run("apply shop.toml").bad(2);
    assert!(failure.contains("--yes"), "{failure}");
    let failure = home.run("apply shop.toml --yes").bad(1);
    assert!(failure.contains("CRM_KEY isn't set"), "{failure}");
    for (old, new, why) in [
        ("[people]", "[peeple]", "unknown field `peeple`"),
        ("\"write\"", "\"writing\"", "unknown variant `writing`"),
        ("\"50\"", "\"fifty\"", "money is written in dollars"),
        ("assistant.js", "nothing.js", "nothing.js can't be read"),
    ] {
        change(&home.path("shop.toml"), old, new);
        let failure = with_key(&home, "apply shop.toml --yes").bad(1);
        assert!(failure.contains(why), "{failure}");
        change(&home.path("shop.toml"), new, old);
    }
    let plan = home.run("apply shop.toml --dry-run --json").json();
    assert_eq!(plan["changes"].as_array().unwrap().len(), 8, "{plan}");
}

#[test]
fn a_file_that_fails_in_the_middle_is_applied_again() {
    let home = shop();
    change(&home.path("shop.toml"), "\"crm\"]", "\"crm\", \"other\"]");
    let failure = with_key(&home, "apply shop.toml --yes").bad(5);
    assert!(failure.contains("may use the tool other"), "{failure}");
    assert!(failure.contains("7 of 9 changes are made"), "{failure}");
    change(&home.path("shop.toml"), "\"crm\", \"other\"]", "\"crm\"]");
    // The key is there by now.
    let applied = home.run("apply shop.toml --yes").good();
    assert!(
        applied.contains("Everything is as the file says."),
        "{applied}"
    );
}

#[test]
fn a_key_is_typed_where_nobody_sees_it() {
    let home = shop();
    let mut terminal = Terminal::new(&home, "apply shop.toml");
    terminal.read_until("[y/N] ");
    terminal.type_line("y");
    terminal.read_until("stays hidden: ");
    terminal.type_line("a-secret-of-mine");
    let (code, text) = terminal.end();
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("a-secret"), "{text}");
    assert!(
        text.contains("The key of web, which is shown only now"),
        "{text}"
    );
}

#[test]
fn doors_are_opened_and_never_shut() {
    let home = shop();
    let doors = r#"
[boundaries.sales]
[boundaries.support.boundaries.eu]

[[boundaries.support.doors]]
door = "among"

[[boundaries.support.doors]]
door = "in"
to = "eu"
from = "sales"

[[boundaries.support.doors]]
door = "out"
from = "eu"

[[doors]]
door = "between"
from = "sales"
to = "support"
"#;
    fs::write(home.path("doors.toml"), doors).unwrap();
    let plan = home.run("apply doors.toml --yes").good();
    assert!(plan.contains("as the file says"), "{plan}");
    let again = home.run("apply doors.toml --dry-run --json").json();
    assert_eq!(again["changes"], json!([]));
    change(
        &home.path("doors.toml"),
        "door = \"among\"",
        "door = \"in\"\nto = \"eu\"",
    );
    fs::write(home.path("no-doors.toml"), "[boundaries.support]\n").unwrap();
    let left = home.run("apply no-doors.toml --dry-run").good();
    for part in [
        "door between all that are inside in support",
        "door from sales, which is outside, to eu in support",
        "door from eu to the outside in support",
        "door from sales to support",
    ] {
        assert!(left.contains(part), "{left}");
    }
    let more = home.run("apply doors.toml --dry-run --json").json();
    let what = "a door from the outside to eu";
    assert_eq!(more["changes"], json!([{"in": "support", "what": what}]));
}
