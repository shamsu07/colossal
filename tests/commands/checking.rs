//! Whether the files of a stopped machine or a backup are as they were written.

use std::collections::BTreeMap;
use std::fs;

use rustix::process::Signal;

use crate::home::Home;
use crate::keeping::{files, on_page};
use crate::providers::Providers;

/// A machine that has done something and was stopped, and a backup of it.
fn stopped() -> Home {
    let providers = Providers::new();
    let mut home = Home::with_shop(&providers);
    home.run("send anna hello --program assistant").good();
    let running = home.run("check shop").bad(1);
    assert!(running.contains("runs already"), "{running}");
    home.signal("shop", Signal::INT);
    assert_eq!(home.see_off("shop"), Some(0));
    home.run("backup shop shop-copy").good();
    home
}

/// Neither may take it, and nothing may change.
fn check_refused(home: &Home, why: &str) {
    let before = files(&home.path("shop-copy"));
    for command in ["check shop-copy", "restore shop-copy new-shop"] {
        let error = home.run(command).bad(1);
        let is_plain = error.contains("shop-copy can't be") && !error.contains("panicked");
        assert!(is_plain, "{why}: {command}: {error}");
    }
    assert_eq!(files(&home.path("new-shop/data")), BTreeMap::new(), "{why}");
    assert_eq!(files(&home.path("shop-copy")), before, "{why}");
}

#[test]
fn a_machine_and_a_backup_are_checked_and_stay_as_they_are() {
    let home = stopped();
    let words = [
        ("shop", "shop/data", "its files can't show it"),
        (
            "shop-copy",
            "shop-copy",
            "has all that `colossal backup` put there",
        ),
    ];
    for (directory, data, words) in words {
        let before = files(&home.path(data));
        let checked = home.run(&format!("check {directory}")).good();
        assert!(checked.contains(words), "{checked}");
        assert!(checked.contains("as record "), "{checked}");
        assert_eq!(files(&home.path(data)), before);
    }
    on_page("colossal check shop-copy");
    home.init("new-shop");
    let refused = home.run("check new-shop").bad(1);
    assert!(refused.contains("never run"), "{refused}");
}

#[test]
fn a_machine_with_damaged_files_is_not_said_to_be_well() {
    let home = stopped();
    for name in ["journal", "state.redb"] {
        let file = home.path("shop/data").join(name);
        let right = fs::read(&file).unwrap();
        fs::write(&file, &right[1..]).unwrap();
        let error = home.run("check shop").bad(1);
        assert!(error.contains("shop can't be used"), "{name}: {error}");
        fs::write(&file, right).unwrap();
    }
    home.run("check shop").good();
}

#[test]
fn a_backup_that_was_cut_short_or_lost_a_file_is_refused() {
    let home = stopped();
    home.init("new-shop");
    for (name, right) in files(&home.path("shop-copy")) {
        let file = home.path("shop-copy").join(&name);
        for end in [0, right.len() / 3, right.len() * 2 / 3, right.len() - 1] {
            fs::write(&file, &right[..end]).unwrap();
            check_refused(&home, &format!("{name}, of which {end} bytes are left"));
        }
        fs::remove_file(&file).unwrap();
        check_refused(&home, &format!("without {name}"));
        fs::write(&file, right).unwrap();
    }
    home.run("check shop-copy").good();
    home.run("restore shop-copy new-shop").good();
}

/// A bit that nothing needs may change unnoticed: the state's file has room that nobody uses.
#[test]
fn a_backup_with_changed_bytes_is_refused() {
    let home = stopped();
    home.init("new-shop");
    let mut found = BTreeMap::new();
    for (name, right) in files(&home.path("shop-copy")) {
        let file = home.path("shop-copy").join(&name);
        let used: Vec<_> = (0..right.len())
            .filter(|place| right[*place] != 0)
            .collect();
        for place in used.iter().step_by((used.len() / 20).max(1)) {
            let mut wrong = right.clone();
            wrong[*place] ^= 0x10;
            fs::write(&file, wrong).unwrap();
            let is_well = home.run("check shop-copy").code == 0;
            assert!(!is_well || name == "state.redb", "byte {place} of {name}");
            if !is_well {
                check_refused(&home, &format!("byte {place} of {name}"));
                *found.entry(name.clone()).or_insert(0) += 1;
            }
        }
        fs::write(&file, right).unwrap();
    }
    assert!(found.contains_key("state.redb"), "{found:?}");
}

/// redb takes the names of its tables for text without looking, and panics if they aren't. Built for
/// release it looks at its checksums first, and says itself what is wrong.
#[test]
fn nobody_has_to_read_a_panic_of_redb() {
    let home = stopped();
    home.init("new-shop");
    let file = home.path("shop-copy/state.redb");
    let mut bytes = fs::read(&file).unwrap();
    let is_name = |place: &usize| bytes[*place..].starts_with(b"position");
    let names: Vec<_> = (0..bytes.len()).filter(is_name).collect();
    for place in names {
        bytes[place] = 0xff;
    }
    fs::write(&file, bytes).unwrap();
    let error = home.run("check shop-copy").bad(1);
    let words = if cfg!(debug_assertions) {
        "redb gave up on the state's file"
    } else {
        "DB corrupted"
    };
    assert!(error.contains(words), "{error}");
    check_refused(&home, "a name that is no text");
}
