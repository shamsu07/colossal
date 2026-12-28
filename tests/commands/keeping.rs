//! What an operator sees and does when something is lost, as `docs/keeping.md` says it.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::Signal;

use crate::home::{Home, Outcome, PATIENCE};
use crate::providers::Providers;

/// The page has these words, too.
pub(crate) fn on_page(words: &'static str) -> &'static str {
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
    home.kill("shop/1");
    let checked = home.run("check shop/1").good();
    assert!(checked.contains("doesn't have everything yet"), "{checked}");
    home.begin("shop/1");
    home.wait_for("shop/1", "Not heard of yet: machine 3");
    home.begin("shop/3");
    home.wait_for(
        "shop/1",
        on_page("this machine has all that the others have"),
    );
    home.run_until("status", "All is well.");
}

pub(crate) fn files(directory: &Path) -> BTreeMap<String, Vec<u8>> {
    let files = fs::read_dir(directory).unwrap().map(|file| {
        let file = file.unwrap();
        let name = file.file_name().into_string().unwrap();
        // A directory has no bytes.
        (name, fs::read(file.path()).unwrap_or_default())
    });
    files.collect()
}

/// Three machines that run, with a program and its tools.
pub(crate) fn three(providers: &Providers) -> Home {
    let mut home = Home::new();
    home.init_three("shop");
    let machines = ["shop/1", "shop/2", "shop/3"];
    for machine in machines {
        home.open_network(machine);
    }
    start(&mut home, &machines);
    home.furnish(providers);
    home
}

/// Returns once all of them answer.
pub(crate) fn start(home: &mut Home, machines: &[&str]) {
    for machine in machines {
        home.begin(machine);
    }
    for machine in machines {
        home.wait_for(machine, "Ready.");
    }
}

/// The machine leaves, as on Ctrl-C.
fn stop(home: &mut Home, machine: &str) {
    home.signal(machine, Signal::INT);
    assert_eq!(home.see_off(machine), Some(0));
}

#[test]
fn one_machine_is_backed_up_while_the_others_go_on() {
    let providers = Providers::new();
    let mut home = three(&providers);
    home.run_until("status", "All is well.");
    let refused = home.run("backup shop/2 shop-copy").bad(1);
    assert!(refused.contains("Stop it first"), "{refused}");
    assert!(!home.path("shop-copy").exists());

    let mut send = home.colossal(&["send", "anna", "hello", "--program", "assistant"]);
    let (answers, answered) = channel();
    let people = thread::spawn(move || {
        // Until nobody listens, which is when the backup is made.
        while answers.send(Instant::now()).is_ok() {
            Outcome::of(&mut send).good();
        }
    });
    stop(&mut home, "shop/2");
    let stopped = Instant::now();
    while answered.recv_timeout(PATIENCE).unwrap() < stopped {}
    let made = home.run(on_page("backup shop/2 shop-copy")).good();
    drop(answered);
    people.join().unwrap();
    assert!(made.contains("the copy is checked"), "{made}");
    assert!(made.contains("The last thing in it happened"), "{made}");
    assert!(made.contains("colossal serve shop/2"), "{made}");
    let names: Vec<_> = files(&home.path("shop-copy")).into_keys().collect();
    assert_eq!(names, ["backup.txt", "journal", "state.redb"]);
    home.serve("shop/2");
    home.run_until("status", "All is well.");

    stop(&mut home, "shop/2");
    let before = files(&home.path("shop-copy"));
    let refused = home.run("backup shop/2 shop-copy").bad(1);
    assert!(
        refused.contains("there is something in shop-copy already"),
        "{refused}"
    );
    assert_eq!(files(&home.path("shop-copy")), before);
}

#[test]
fn a_backup_that_is_interrupted_can_be_made_again() {
    let providers = Providers::new();
    let mut home = Home::with_shop(&providers);
    for text in ["keep color red", "hello"] {
        let send = ["send", "anna", text, "--program", "assistant"];
        Outcome::of(&mut home.colossal(&send)).good();
    }
    stop(&mut home, "shop");
    home.run("backup shop right").good();
    let right = files(&home.path("right"));
    let end = Instant::now() + PATIENCE;
    let (mut tries, mut halves) = (0, 0);
    while tries < 10 || halves == 0 {
        assert!(Instant::now() < end, "none was interrupted in the middle");
        let name = format!("copy-{tries}");
        let copy = home.path(&name);
        let mut backup = home.colossal(&["backup", "shop", &name]);
        let mut backup = backup.stdout(Stdio::null()).spawn().unwrap();
        while !copy.join("unfinished").exists() && backup.try_wait().unwrap().is_none() {}
        thread::sleep(Duration::from_millis(tries % 10));
        backup.kill().unwrap();
        backup.wait().unwrap();
        if !copy.join("journal").exists() {
            halves += 1;
            home.run(&format!("backup shop {name}")).good();
        }
        let mut found = files(&copy);
        found.remove("unfinished");
        assert_eq!(found, right, "{name}");
        tries += 1;
    }
}
