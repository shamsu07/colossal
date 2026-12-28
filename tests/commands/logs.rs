//! What agents' programs log, as Docker and systemd collect it.

use std::fs;

use serde_json::json;

use crate::home::Home;

#[test]
fn a_machine_prints_what_programs_log() {
    let mut home = Home::new();
    home.init("shop");
    home.serve("shop");
    // It logs that and breaks.
    fs::write(home.path("teller.js"), "~").unwrap();
    let file = "[boundaries.support]\nprograms = { teller = \"teller.js\" }\n";
    fs::write(home.path("shop.toml"), file).unwrap();
    home.run("apply shop.toml --yes").good();
    home.run("send anna hello --in support --program teller --wait 0")
        .good();
    let lines = home.lines_until(|line| line["trouble"].is_string());
    let mut first = lines[0].clone();
    let version = first["version"].take();
    assert!(version.as_u64() > Some(0), "{version}");
    assert_eq!(
        first,
        json!({
            "boundary": "support", "program": "teller", "version": null,
            "agent": "anna", "turn": 1, "step": 1, "text": "~",
        })
    );
    // What the machine says itself isn't among it.
    assert!(home.said("shop").contains("Ready."));
}
