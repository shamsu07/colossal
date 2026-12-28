//! What an operator sees and does when something is lost, as `docs/keeping.md` says it.

use std::fs;
use std::path::Path;

use crate::home::Home;

/// The page has these words, too.
fn on_page(words: &'static str) -> &'static str {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/keeping.md");
    let page = fs::read_to_string(page).unwrap();
    assert!(page.contains(words), "the page never says {words}");
    words
}

#[test]
fn init_says_that_a_copy_has_to_be_kept() {
    let home = Home::new();
    let made = home.run("init shop --machines a:7000,b:7000,c:7000").good();
    assert!(made.contains("Keep one copy of all of them in a safe place"));
}

#[test]
fn a_machine_with_an_empty_disk_says_whom_it_waits_for() {
    let mut home = Home::new();
    home.init_three("shop");
    home.begin("shop/1");
    home.begin("shop/2");
    home.wait_for("shop/1", "Not heard of yet: machine 3");
    home.begin("shop/3");
    for machine in ["shop/1", "shop/2", "shop/3"] {
        home.wait_for(machine, "Ready.");
    }
    home.run_until("status", "All is well.");

    home.kill("shop/1");
    let data = home.path("shop/1/data");
    fs::remove_dir_all(&data).unwrap();
    fs::create_dir(&data).unwrap();
    home.kill("shop/3");
    home.begin("shop/1");
    home.wait_for("shop/1", on_page("Not heard of yet: machine 3"));
    home.begin("shop/3");
    home.wait_for(
        "shop/1",
        on_page("this machine has all that the others have"),
    );
    home.run_until("status", "All is well.");
}
