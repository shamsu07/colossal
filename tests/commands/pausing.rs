//! Where people learn that everything around them is paused.

use std::fs;

use serde_json::{Value, json};

use crate::home::{Home, Outcome, words};
use crate::providers::Providers;

/// A shop with a boundary in a boundary. Returns the key of a person who is at home in the inner one.
fn shop(providers: &Providers) -> (Home, String) {
    let home = Home::with_shop(providers);
    let file = "[boundaries.support.boundaries.eu]\n\
                programs = { assistant = \"assistant.js\" }\n\
                people = { web = [\"read\", \"write\"] }\n";
    fs::write(home.path("support.toml"), file).unwrap();
    let applied = home.run("apply support.toml --yes --json").json();
    let mut keys = Vec::new();
    find_keys(&applied, &mut keys);
    (home, keys.remove(0))
}

fn find_keys(value: &Value, keys: &mut Vec<String>) {
    match value {
        Value::String(text) if text.starts_with("colossal_") => keys.push(text.clone()),
        Value::Object(fields) => fields.values().for_each(|it| find_keys(it, keys)),
        Value::Array(items) => items.iter().for_each(|it| find_keys(it, keys)),
        Value::String(_) | Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// No command does that.
fn pause(home: &Home, place: &str) {
    let known = fs::read_to_string(home.path(".config/colossal/clusters.toml")).unwrap();
    let key = known.split('"').find(|it| it.starts_with("colossal_"));
    let door = home.door(1);
    let url = format!("http://127.0.0.1:{door}/v1/boundary/pause?in={place}");
    let request = ureq::post(url).header("authorization", format!("Bearer {}", key.unwrap()));
    request.send_empty().unwrap();
}

#[test]
fn whoever_is_in_a_paused_boundary_learns_what_lets_it_go_on() {
    let providers = Providers::new();
    let (home, web) = shop(&providers);
    let as_web = |line: &str| {
        let url = format!("http://127.0.0.1:{}", home.door(1));
        let mut command = home.colossal(&words(line));
        Outcome::of(command.env("COLOSSAL_URL", url).env("COLOSSAL_KEY", &web))
    };
    let nothing = "Nothing waits for a person.\n";
    assert_eq!(home.run("stuck --in support/eu").good(), nothing);
    assert_eq!(as_web("stuck").good(), nothing);
    pause(&home, "support");

    let help =
        "Everything in support is paused. This lets it go on:\n  colossal resume --in support\n";
    assert_eq!(home.run("stuck --in support/eu").good(), help);
    let stuck = home.run("stuck --in support/eu --json").json();
    assert_eq!(stuck, json!({"items": [], "paused": {"in": "support"}}));
    let further_out = as_web("stuck").good();
    assert!(
        further_out.contains("paused, from further out"),
        "{further_out}"
    );
    // Nobody at home around it has to wait for that.
    assert_eq!(home.run("stuck").good(), nothing);
    assert!(home.run("status").good().contains("All is well."));

    let send = "send bea hello --in support/eu --program assistant --wait 1";
    let waited = home.run(send).bad(8);
    assert!(
        waited.starts_with("bea has it, and can't answer yet. "),
        "{waited}"
    );
    assert_eq!(waited.matches(help).count(), 1, "{waited}");
    let waited = home.run(&format!("{send} --json")).bad(8);
    let first = waited.lines().next().unwrap();
    assert_eq!(first, r#"{"paused":{"in":"support"}}"#);
    let why = home.run("why bea --in support/eu").good();
    assert!(why.contains(help), "{why}");

    home.run("resume --in support --yes").good();
    home.run_until("agent bea --in support/eu", "you said: hello");
    assert_eq!(home.run("stuck --in support/eu").good(), nothing);
    let sent = home.run("send bea hello --in support/eu");
    assert_eq!((sent.code, &*sent.error), (0, ""));
}
