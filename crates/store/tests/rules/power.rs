//! Power cuts at every write, sync and change of a name while a checkpoint is written, a copy comes
//! in or a store opens. The log is always there, as a node's own is, and says the same afterwards.

use std::cell::Cell;

use colossal_core::testing::assert_same;
use colossal_core::{Entry, RecordNumber};
use colossal_store::Store;
use colossal_store::faults::SimulatedDisk;

use crate::node::{History, apply, checkpoint, copy, history, last, open, rows_of, sums_of};

/// What is tried for each point.
const SEEDS: u64 = 8;

/// Cuts the power at each operation of `act` in turn, on a disk made by `prepare`. `check` gets what
/// is left of the disk, and whether `act` had returned before.
fn cut_everywhere<T>(
    prepare: impl Fn() -> (SimulatedDisk, T),
    act: impl Fn(&SimulatedDisk, T) -> colossal_store::Result<()>,
    check: impl Fn(&SimulatedDisk, bool),
) {
    let mut points = 0;
    loop {
        let (disk, prepared) = prepare();
        disk.cut_power_after(disk.operations() + points);
        let is_done = act(&disk, prepared).is_ok();
        for seed in 0..SEEDS {
            check(&disk.after_power_cut(seed), is_done);
        }
        if is_done {
            break;
        }
        points += 1;
    }
    println!("{points} points");
    assert!(points > 3, "nothing was cut");
}

/// Opens the store, applies the rest of the log, and compares. Returns where it was at the start.
fn check_state(disk: &SimulatedDisk, trimmed: RecordNumber, all: &History) -> RecordNumber {
    let (entries, rows) = all;
    let mut store = open(disk, trimmed, entries).unwrap();
    assert_eq!(disk.files(), 1, "nothing is left of a copy");
    let opened_at = store.applied();
    let rest = entries.iter().filter(|entry| entry.number > opened_at);
    apply(&mut store, &rest.cloned().collect::<Vec<_>>());
    assert_same(store.rows(), rows);
    // The sums cover rows that should be gone too.
    if store.saved() < store.applied() {
        checkpoint(&mut store).unwrap();
    }
    assert_eq!(*store.sums(), sums_of(entries));
    opened_at
}

#[test]
fn a_checkpoint_is_there_as_a_whole_or_not_at_all() {
    let all = history(200);
    let (first, second) = all.0.split_at(120);
    cut_everywhere(
        || {
            let disk = SimulatedDisk::default();
            let mut store = open(&disk, RecordNumber(0), first).unwrap();
            apply(&mut store, first);
            checkpoint(&mut store).unwrap();
            apply(&mut store, second);
            (disk, store)
        },
        |_, mut store| checkpoint(&mut store),
        |disk, is_done| {
            // The first checkpoint is what the log was trimmed to.
            let opened_at = check_state(disk, last(first), &all);
            assert!(
                !is_done || opened_at == last(second),
                "it was said to be written"
            );
        },
    );
}

#[test]
fn a_new_store_opens_after_a_cut_at_any_point_of_making_it() {
    let all = history(20);
    cut_everywhere(
        || (SimulatedDisk::default(), ()),
        |disk, ()| open(disk, RecordNumber(0), &all.0).map(drop),
        |disk, _| assert_eq!(check_state(disk, RecordNumber(0), &all), RecordNumber(0)),
    );
}

/// A follower with a checkpoint of the first part of the log, and a leader with all of it.
fn follower_and_leader(first: &[Entry], all: &[Entry]) -> (SimulatedDisk, (Store, Store)) {
    let disks = [SimulatedDisk::default(), SimulatedDisk::default()];
    let stores = [(first, &disks[0]), (all, &disks[1])].map(|(entries, disk)| {
        let mut store = open(disk, RecordNumber(0), entries).unwrap();
        apply(&mut store, entries);
        checkpoint(&mut store).unwrap();
        store
    });
    let [disk, _] = disks;
    (disk, stores.into())
}

#[test]
fn a_copy_that_the_log_never_heard_of_leaves_no_trace() {
    let all = history(200).0;
    let first = &all[..80];
    let before = (first.to_vec(), rows_of(first));
    cut_everywhere(
        || follower_and_leader(first, &all),
        |_, (follower, leader)| {
            // The log can't say any more that it starts there.
            copy(&leader, &follower).map(drop)
        },
        |disk, _| assert_eq!(check_state(disk, last(first), &before), last(first)),
    );
}

/// A node may close after its log said that it starts there, and before the copy took its place.
#[test]
fn a_whole_copy_is_still_there_when_the_store_opens_again() {
    let all = history(200);
    let copied = last(&all.0);
    let (disk, (follower, leader)) = follower_and_leader(&all.0[..80], &all.0);
    drop(copy(&leader, &follower).unwrap());
    drop(follower);
    assert_eq!(check_state(&disk, copied, &all), copied);
}

#[test]
fn a_whole_copy_goes_when_another_begins() {
    let all = history(200).0;
    let (disk, (follower, leader)) = follower_and_leader(&all[..80], &all);
    drop(copy(&leader, &follower).unwrap());
    assert_eq!(disk.files(), 2);
    let incoming = follower.receive().unwrap();
    assert_eq!(disk.files(), 2, "the state and the new copy");
    drop(incoming);
    assert_eq!(disk.files(), 1);
}

#[test]
fn a_copy_takes_the_place_of_the_state_with_the_log() {
    let all = history(200);
    let (first, copied) = (&all.0[..80], last(&all.0));
    let before = (first.to_vec(), rows_of(first));
    let log_is_new = Cell::new(false);
    cut_everywhere(
        || {
            log_is_new.set(false);
            follower_and_leader(first, &all.0)
        },
        |_, (mut follower, leader)| {
            let whole = copy(&leader, &follower)?;
            assert_eq!(whole.record(), copied);
            log_is_new.set(true);
            follower.replace(whole)
        },
        |disk, _| {
            if log_is_new.get() {
                assert_eq!(check_state(disk, copied, &all), copied);
            } else {
                assert_eq!(check_state(disk, last(first), &before), last(first));
            }
        },
    );
}
