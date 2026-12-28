//! New versions of a program, and the way back.

use std::fs;

use crate::home::Home;
use crate::providers::Providers;

const OTHER: &str = r#"{"status":"done","result":"new","effects":[]}"#;

#[test]
fn a_new_version_is_taken_back() {
    let home = Home::with_shop(&Providers::new());
    let failure = home.run("rollback assistant").bad(5);
    assert!(failure.contains("no version before"), "{failure}");
    home.run("send anna hello --program assistant").good();

    fs::write(home.path("other.js"), OTHER).unwrap();
    let said = home.run("deploy other.js --name assistant").good();
    assert!(
        said.contains("1 agents run it from their next turn on"),
        "{said}"
    );
    assert_eq!(home.run("send anna hello").good(), "new\n");
    let same = home.run("deploy other.js --name assistant").good();
    assert!(same.contains("Nothing was changed"), "{same}");
    let said = home.run("rollback assistant").good();
    assert_eq!(home.run("send anna hello").good(), "you said: hello\n");
    // It says how to undo that, too.
    let undo = said
        .split('`')
        .nth(1)
        .unwrap()
        .strip_prefix("colossal ")
        .unwrap();
    home.run(undo).good();
    assert_eq!(home.run("send anna hello").good(), "new\n");
}

#[test]
fn a_program_that_cant_be_one_changes_nothing() {
    let home = Home::with_shop(&Providers::new());
    let failure = home.run("deploy nothing.js").bad(1);
    assert!(failure.contains("nothing.js can't be read"), "{failure}");
    fs::write(home.path("wrong.js"), "!SyntaxError: x").unwrap();
    let failure = home.run("deploy wrong.js --name assistant").bad(6);
    assert!(failure.contains("SyntaxError: x"), "{failure}");
    fs::write(home.path("agent.ts"), "").unwrap();
    let failure = home.run("deploy agent.ts").bad(1);
    assert!(
        failure.contains("Install the library for agents"),
        "{failure}"
    );
}
