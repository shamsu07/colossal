//! What a node relies on besides coming back after a power cut.

use std::sync::mpsc::channel;
use std::thread;

use colossal_core::RecordNumber;
use colossal_store::faults::SimulatedDisk;
use colossal_store::{Checkpoint, Error, Log, Memory, Received, Room, Store};

use crate::node::{apply, assert_same, checkpoint, copy, history, last, open, sums_of};

const PLENTY: Memory = Memory {
    changes: 1 << 30,
    cache: 1 << 20,
};

#[test]
fn a_state_that_does_not_fit_its_log_is_refused() {
    let (entries, _) = history(60);
    let disk = SimulatedDisk::default();
    let mut store = open(&disk, RecordNumber(0), &entries).unwrap();
    apply(&mut store, &entries);
    checkpoint(&mut store).unwrap();
    drop(store);

    let last = last(&entries);
    let right = Log {
        id: 7,
        trimmed: last,
        last,
    };
    let before = RecordNumber(last.0 - 1);
    let after = RecordNumber(last.0 + 1);
    let of_another = Log { id: 8, ..right };
    let lost_its_end = Log {
        trimmed: before,
        last: before,
        ..right
    };
    let trimmed_too_far = Log {
        trimmed: after,
        last: after,
        ..right
    };
    for log in [of_another, lost_its_end, trimmed_too_far] {
        let refused = Store::open_simulated(&disk, log, PLENTY).unwrap_err();
        assert!(matches!(refused, Error::WrongLog { state } if state == last));
    }
    Store::open_simulated(&disk, right, PLENTY).unwrap();
    let nothing = SimulatedDisk::default();
    let refused = Store::open_simulated(&nothing, right, PLENTY).unwrap_err();
    assert!(matches!(refused, Error::WrongLog { state } if state == RecordNumber(0)));
}

#[test]
fn a_checkpoint_from_before_a_copy_took_over_changes_nothing() {
    let (entries, rows) = history(200);
    let new = || open(&SimulatedDisk::default(), RecordNumber(0), &entries).unwrap();
    let (mut behind, mut ahead) = (new(), new());
    apply(&mut behind, &entries[..80]);
    apply(&mut ahead, &entries);
    checkpoint(&mut ahead).unwrap();

    let old = behind.checkpoint().unwrap().unwrap();
    behind.replace(copy(&ahead, &behind).unwrap()).unwrap();
    behind.finish(&old.write().unwrap()).unwrap();
    assert_same(behind.rows(), &rows);
    assert_eq!(behind.sums(), ahead.sums());
}

#[test]
fn a_damaged_or_misplaced_piece_is_refused() {
    let (entries, _) = history(200);
    let mut from = open(&SimulatedDisk::default(), RecordNumber(0), &entries).unwrap();
    apply(&mut from, &entries[..100]);
    checkpoint(&mut from).unwrap();
    let earlier: Vec<_> = from.copy().unwrap().map(Result::unwrap).collect();
    apply(&mut from, &entries[100..]);
    checkpoint(&mut from).unwrap();
    let pieces: Vec<_> = from.copy().unwrap().map(Result::unwrap).collect();
    assert!(pieces.len() > 1);

    let disk = SimulatedDisk::default();
    let to = open(&disk, RecordNumber(0), &[]).unwrap();
    let is_refused = |pieces: &[&Vec<u8>]| {
        let mut incoming = to.receive().unwrap();
        for piece in pieces {
            match incoming.take(piece) {
                Ok(Received::Part(rest)) => incoming = *rest,
                Ok(Received::Whole(_)) => return false,
                Err(Error::Damaged(_)) => {
                    assert_eq!(disk.files(), 1, "the rest of the copy is gone");
                    return true;
                }
                Err(error) => panic!("{error}"),
            }
        }
        panic!("a copy ends with its whole");
    };
    let (rows, end) = (&pieces[0], pieces.last().unwrap());
    assert!(!is_refused(&pieces.iter().collect::<Vec<_>>()));
    assert!(is_refused(&[end]), "the rows are missing");
    assert!(is_refused(&[rows, rows]), "it came twice");
    assert!(is_refused(&[rows, earlier.last().unwrap()]), "mixed");
    for place in (0..rows.len()).step_by(97) {
        let mut damaged = rows.clone();
        damaged[place] ^= 4;
        assert!(is_refused(&[&damaged]), "at {place}");
        assert!(is_refused(&[&rows[..place].to_vec()]), "cut at {place}");
    }
}

#[test]
fn room_ends_when_changes_outgrow_the_disk() {
    let (entries, _) = history(200);
    let small = Memory {
        changes: 40 << 10,
        cache: 1 << 20,
    };
    let log = Log {
        id: 7,
        trimmed: RecordNumber(0),
        last: last(&entries),
    };
    let mut store = Store::open_simulated(&SimulatedDisk::default(), log, small).unwrap();
    let mut entries = entries.into_iter();
    let mut fill = |store: &mut Store| {
        let mut count = 0;
        while store.room() == Room::Enough {
            store.apply(entries.next().unwrap()).unwrap();
            count += 1;
        }
        count
    };
    assert!(fill(&mut store) > 5);
    assert_eq!(store.room(), Room::Low);
    let checkpoint = store.checkpoint().unwrap().unwrap();
    assert!(fill(&mut store) > 5, "it goes on during a checkpoint");
    assert_eq!(store.room(), Room::None);
    assert!(store.checkpoint().unwrap().is_none(), "one at a time");
    store.finish(&checkpoint.write().unwrap()).unwrap();
    assert_eq!(store.room(), Room::Low);
}

#[test]
fn a_real_disk_takes_checkpoints_while_records_are_applied() {
    let (entries, rows) = history(400);
    let directories = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let log = Log {
        id: 7,
        trimmed: RecordNumber(0),
        last: last(&entries),
    };
    let mut store = Store::open(directories[0].path(), log, PLENTY).unwrap();
    let (to_write, checkpoints) = channel::<Checkpoint>();
    let (to_finish, written) = channel();
    let writer = thread::spawn(move || {
        for checkpoint in checkpoints {
            to_finish.send(checkpoint.write().unwrap()).unwrap();
        }
    });
    for (place, entry) in entries.iter().enumerate() {
        store.apply(entry.clone()).unwrap();
        match place % 50 {
            0 => to_write.send(store.checkpoint().unwrap().unwrap()).unwrap(),
            49 => store.finish(&written.recv().unwrap()).unwrap(),
            _ => {}
        }
    }
    drop(to_write);
    writer.join().unwrap();
    drop(store);

    let mut store = Store::open(directories[0].path(), log, PLENTY).unwrap();
    assert_eq!(store.saved(), entries[350].number);
    apply(&mut store, &entries[351..]);
    assert_same(store.rows(), &rows);
    checkpoint(&mut store).unwrap();
    assert_eq!(*store.sums(), sums_of(&entries));

    let mut other = Store::open(directories[1].path(), log, PLENTY).unwrap();
    other.replace(copy(&store, &other).unwrap()).unwrap();
    assert_same(other.rows(), &rows);
    drop(other);
    let after = Log {
        trimmed: log.last,
        ..log
    };
    let other = Store::open(directories[1].path(), after, PLENTY).unwrap();
    assert_eq!(other.sums(), store.sums());
}

#[test]
fn a_store_that_missed_something_takes_no_more_records() {
    let (entries, _) = history(60);
    let is_over = |store: &mut Store| {
        assert!(store.apply(entries[59].clone()).is_err());
        assert!(matches!(store.checkpoint(), Err(Error::Failed)));
    };
    let mut store = open(&SimulatedDisk::default(), RecordNumber(0), &entries).unwrap();
    apply(&mut store, &entries[..30]);
    assert!(store.apply(entries[29].clone()).is_err(), "it came twice");
    is_over(&mut store);

    let disk = SimulatedDisk::default();
    let mut store = open(&disk, RecordNumber(0), &entries).unwrap();
    apply(&mut store, &entries[..30]);
    checkpoint(&mut store).unwrap();
    drop(store);
    // It has nothing in its cache yet.
    let mut store = open(&disk, RecordNumber(0), &entries).unwrap();
    disk.cut_power_after(disk.operations());
    let mut rest = entries[30..59].iter();
    assert!(rest.any(|entry| store.apply(entry.clone()).is_err()));
    is_over(&mut store);
}
