//! What an operator sees and does when something is lost, as `docs/keeping.md` says it.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::thread;
use std::time::Duration;

use rustix::process::Signal;

use crate::home::{Home, Outcome};
use crate::providers::Providers;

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

fn files(directory: &Path) -> BTreeMap<String, Vec<u8>> {
    let files = fs::read_dir(directory).unwrap().map(|file| {
        let file = file.unwrap();
        let name = file.file_name().into_string().unwrap();
        // A directory has no bytes.
        (name, fs::read(file.path()).unwrap_or_default())
    });
    files.collect()
}

/// Three machines that run, with a program and its tools.
fn three(providers: &Providers) -> Home {
    let mut home = Home::new();
    home.init_three("shop");
    let machines = ["shop/1", "shop/2", "shop/3"];
    for machine in machines {
        home.open_network(machine);
        home.begin(machine);
    }
    for machine in machines {
        home.wait_for(machine, "Ready.");
    }
    home.furnish(providers);
    home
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

    let sends: Vec<_> = (0..40)
        .map(|number| {
            let text = format!("message {number}");
            (
                home.colossal(&["send", "anna", &text, "--program", "assistant"]),
                text,
            )
        })
        .collect();
    let people = thread::spawn(move || {
        for (mut send, text) in sends {
            let reply = Outcome::of(&mut send).good();
            assert!(reply.contains(&text), "{reply}");
        }
    });
    stop(&mut home, "shop/2");
    let made = home.run(on_page("backup shop/2 shop-copy")).good();
    assert!(!people.is_finished(), "nothing went on meanwhile");
    assert!(made.contains("the copy is checked"), "{made}");
    assert!(made.contains("The last thing in it happened"), "{made}");
    assert!(made.contains("colossal serve shop/2"), "{made}");
    let names: Vec<_> = files(&home.path("shop-copy")).into_keys().collect();
    assert_eq!(names, ["journal", "state.redb"]);
    home.serve("shop/2");
    people.join().unwrap();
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
    let mut halves = 0;
    for delay in 0..40 {
        let name = format!("copy-{delay}");
        let mut backup = home.colossal(&["backup", "shop", &name]);
        let mut backup = backup.stdout(Stdio::null()).spawn().unwrap();
        thread::sleep(Duration::from_millis(delay));
        backup.kill().unwrap();
        backup.wait().unwrap();
        let copy = home.path(&name);
        if !copy.join("journal").exists() {
            halves += u32::from(copy.exists());
            home.run(&format!("backup shop {name}")).good();
        }
        let mut found = files(&copy);
        found.remove("unfinished");
        assert_eq!(found, right, "killed after {delay} ms");
    }
    assert!(halves > 0, "none was interrupted in the middle");
}
