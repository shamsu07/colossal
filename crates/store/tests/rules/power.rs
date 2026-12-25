//! Power cuts at every write, sync and change of a name while a checkpoint is written, a copy comes
//! in or a store opens. The log is always there, as a node's own is, and says the same afterwards.

use std::cell::Cell;
use std::collections::BTreeMap;

use colossal_core::{Entry, Key, Limits, RecordNumber, Row};
use colossal_store::faults::SimulatedDisk;
use colossal_store::{Received, Store, Whole};

use crate::node::{assert_same, open};
use crate::scripts::world;
use crate::stranger::{Dice, stranger};

/// What is tried for each point.
const SEEDS: u64 = 8;

/// A log, and the rows that it leads to.
type History = (Vec<Entry>, BTreeMap<Key, Row>);

/// The log of a world with a bit of everything.
fn history(records: usize) -> History {
    let mut dice = Dice(1);
    let mut world = world(stranger, Limits::NONE);
    while world.state.entries().len() < records {
        crate::random::ask(&mut world, dice.roll(u64::MAX), &mut dice);
        for _ in 0..4 {
            let moves = world.moves();
            if !moves.is_empty() {
                let index = dice.roll(u64::try_from(moves.len()).unwrap());
                world.make(moves[usize::try_from(index).unwrap()].clone());
            }
        }
    }
    let mut entries = world.state.entries();
    entries.truncate(records);
    let rows = rows_of(&entries);
    (entries, rows)
}

fn rows_of(entries: &[Entry]) -> BTreeMap<Key, Row> {
    let mut rows = BTreeMap::new();
    for entry in entries {
        colossal_core::apply(&mut rows, entry.clone()).unwrap();
    }
    rows
}

fn apply(store: &mut Store, entries: &[Entry]) {
    for entry in entries {
        store.apply(entry.clone()).unwrap();
    }
}

fn checkpoint(store: &mut Store) -> colossal_store::Result<()> {
    let checkpoint = store.checkpoint()?.unwrap();
    store.finish(&checkpoint.write()?)
}

fn last(entries: &[Entry]) -> RecordNumber {
    entries.last().unwrap().number
}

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
    // The sums hold too, since a copy is only taken if they are those of its rows.
    if store.saved() < store.applied() {
        checkpoint(&mut store).unwrap();
    }
    let elsewhere = open(&SimulatedDisk::default(), RecordNumber(0), &[]).unwrap();
    copy(&store, &elsewhere).unwrap();
    opened_at
}

fn copy(from: &Store, to: &Store) -> colossal_store::Result<Whole> {
    let mut incoming = to.receive()?;
    for piece in from.copy()? {
        match incoming.take(&piece?)? {
            Received::Part(rest) => incoming = *rest,
            Received::Whole(whole) => return Ok(whole),
        }
    }
    panic!("a copy ends with its whole");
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
            // It is as if the power went before the log could say that it starts there.
            std::mem::forget(copy(&leader, &follower)?);
            Ok(())
        },
        |disk, _| assert_eq!(check_state(disk, last(first), &before), last(first)),
    );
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
