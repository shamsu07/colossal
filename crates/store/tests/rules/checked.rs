//! Reading a state that must not change, such as a backup or all that is left of a machine.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use colossal_core::testing::{Dice, assert_same};
use colossal_core::{Entry, RecordNumber};
use colossal_store::faults::SimulatedDisk;
use colossal_store::{Error, Log, Memory, Store, copy_files};
use tempfile::TempDir;

use crate::node::{apply, checkpoint, copy, history, last, open};

const MEMORY: Memory = Memory {
    changes: 1 << 30,
    cache: 1 << 20,
};

fn log(entries: &[Entry]) -> Log {
    Log {
        id: 7,
        trimmed: RecordNumber(0),
        last: last(entries),
    }
}

fn files(directory: &Path) -> BTreeMap<String, Vec<u8>> {
    let files = fs::read_dir(directory).unwrap().map(|file| {
        let file = file.unwrap();
        let name = file.file_name().into_string().unwrap();
        (name, fs::read(file.path()).unwrap())
    });
    files.collect()
}

/// The files of a machine that has ended, and those of one that was killed while it went on, with a
/// copy that wasn't whole.
fn after_the_end(entries: &[Entry]) -> [TempDir; 2] {
    let directory = tempfile::tempdir().unwrap();
    let mut store = Store::open(directory.path(), log(entries), MEMORY).unwrap();
    for part in entries.chunks(entries.len().div_ceil(4)) {
        apply(&mut store, part);
        checkpoint(&mut store).unwrap();
    }
    let incoming = store.receive().unwrap();
    let killed = tempfile::tempdir().unwrap();
    for (name, bytes) in files(directory.path()) {
        fs::write(killed.path().join(name), bytes).unwrap();
    }
    drop((incoming, store));
    [directory, killed]
}

#[test]
fn a_state_is_checked_and_gone_on_with_while_its_files_stay_as_they_are() {
    let (entries, rows) = history(200);
    let ended = after_the_end(&entries[..150]);
    assert!(files(ended[1].path()).len() > 1, "a copy was coming in");
    for directory in &ended {
        let before = files(directory.path());
        let mut store = Store::open_checked(directory.path(), log(&entries), MEMORY).unwrap();
        assert_eq!(store.applied(), last(&entries[..150]));
        apply(&mut store, &entries[150..]);
        checkpoint(&mut store).unwrap();
        assert_same(store.rows(), &rows);
        drop(store);
        assert_eq!(files(directory.path()), before);
    }
}

#[test]
fn damage_is_found_unless_it_changes_nothing() {
    let (entries, rows) = history(200);
    for directory in &after_the_end(&entries) {
        let open = || Store::open_checked(directory.path(), log(&entries), MEMORY);
        let path = directory.path().join("state.redb");
        let whole = fs::read(&path).unwrap();
        let mut found = 0;
        for seed in 0..300 {
            let mut dice = Dice(seed);
            let mut bytes = whole.clone();
            let place = dice.roll(bytes.len().try_into().unwrap());
            bytes[usize::try_from(place).unwrap()] ^= 1 << dice.roll(8);
            fs::write(&path, bytes).unwrap();
            match open() {
                Ok(store) => assert_same(store.rows(), &rows),
                Err(_) => found += 1,
            }
        }
        // Most of the file is room that nothing uses.
        assert!(found > 10, "only {found} of 300 were found");
        fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        assert!(open().is_err());
    }
}

/// No row is wrong then, but another part of the log would follow.
#[test]
fn a_state_that_says_that_it_ends_elsewhere_is_damaged() {
    let (entries, _) = history(200);
    let [directory, _] = after_the_end(&entries);
    let path = directory.path().join("state.redb");
    let whole = fs::read(&path).unwrap();
    let position = [&7_u128.to_le_bytes()[..], &last(&entries).0.to_le_bytes()].concat();
    let is_there = |place: &usize| whole[*place..].starts_with(&position);
    let places: Vec<_> = (0..whole.len()).filter(is_there).collect();
    assert!(!places.is_empty());
    // The log goes on, so either end would fit it.
    let log = Log {
        last: RecordNumber(last(&entries).0 + 1),
        ..log(&entries)
    };
    Store::open_checked(directory.path(), log, MEMORY).unwrap();
    let mut bytes = whole.clone();
    for place in places {
        bytes[place + 16] ^= 1;
    }
    fs::write(&path, bytes).unwrap();
    let error = Store::open_checked(directory.path(), log, MEMORY).unwrap_err();
    assert!(!matches!(error, Error::WrongLog { .. }), "{error}");
}

/// The log starts after another machine's copy already, and then the power goes.
#[test]
fn a_copy_that_is_about_to_be_the_state_is_backed_up_with_it() {
    let (entries, rows) = history(200);
    let mut ahead = open(&SimulatedDisk::default(), RecordNumber(0), &entries).unwrap();
    apply(&mut ahead, &entries);
    checkpoint(&mut ahead).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let behind = Store::open(directory.path(), log(&entries[..50]), MEMORY).unwrap();
    copy(&ahead, &behind).unwrap();
    drop(behind);

    let backup = tempfile::tempdir().unwrap();
    copy_files(directory.path(), backup.path()).unwrap();
    assert_eq!(files(directory.path()), files(backup.path()));
    let log = Log {
        trimmed: last(&entries),
        ..log(&entries)
    };
    let store = Store::open_checked(backup.path(), log, MEMORY).unwrap();
    assert_same(store.rows(), &rows);
}
