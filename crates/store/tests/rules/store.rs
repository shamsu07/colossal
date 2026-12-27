//! What a node relies on besides coming back after a power cut.

use std::iter;
use std::sync::mpsc::channel;
use std::thread;

use colossal_core::testing::scripts::{HOME, ROOM, build};
use colossal_core::testing::{Dice, assert_same, stranger};
use colossal_core::{BoundaryChange, Command, Entry, Limits, Millis, Name, RecordNumber};
use colossal_store::faults::SimulatedDisk;
use colossal_store::{Checkpoint, Error, Log, Memory, Received, Room, Store};

use crate::node::{apply, checkpoint, copy, history, last, open, sums_of};
use crate::scripts::{message, request, world};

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
    let copied = &entries[..150];
    let new = || open(&SimulatedDisk::default(), RecordNumber(0), &entries).unwrap();
    let (mut behind, mut ahead) = (new(), new());
    apply(&mut behind, &entries[..80]);
    apply(&mut ahead, copied);
    checkpoint(&mut ahead).unwrap();

    let old = behind.checkpoint().unwrap().unwrap();
    behind.replace(copy(&ahead, &behind).unwrap()).unwrap();
    assert_eq!(behind.sums(), ahead.sums());
    apply(&mut behind, &entries[150..]);
    let new = behind.checkpoint().unwrap().unwrap();
    behind.finish(&old.write().unwrap()).unwrap();
    assert_eq!(behind.saved(), last(copied));
    assert_same(behind.rows(), &rows);
    behind.finish(&new.write().unwrap()).unwrap();
    assert_eq!(*behind.sums(), sums_of(&entries));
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
    let mut wrong_sums = end.clone();
    *wrong_sums.last_mut().unwrap() ^= 1;
    let checksum = crc32fast::hash(&wrong_sums[4..]);
    wrong_sums[..4].copy_from_slice(&checksum.to_le_bytes());
    assert!(is_refused(&[rows, &wrong_sums]), "the sums differ");
    for place in (0..rows.len()).step_by(97) {
        let mut damaged = rows.clone();
        damaged[place] ^= 4;
        assert!(is_refused(&[&damaged]), "at {place}");
        assert!(is_refused(&[&rows[..place].to_vec()]), "cut at {place}");
    }
}

#[test]
fn room_ends_when_changes_outgrow_the_disk() {
    let mut world = world(stranger, Limits::NONE).with_agent(1, "hello");
    let texts: Vec<_> = (0..90).map(|_| vec![b'm'; 10_000]).collect();
    for (nonce, text) in (10..).zip(texts) {
        world.apply_unchecked(message(request(&world, nonce), text));
    }
    let entries = world.state.entries();
    let small = Memory {
        changes: 600_000,
        cache: 1 << 20,
    };
    let log = Log {
        id: 7,
        trimmed: RecordNumber(0),
        last: last(&entries),
    };
    let mut store = Store::open_simulated(&SimulatedDisk::default(), log, small).unwrap();
    let mut entries = entries.into_iter();
    let small = entries.len() - 90;
    for entry in entries.by_ref().take(small) {
        store.apply(entry).unwrap();
    }
    // Three hundred thousand bytes are a bit less than thirty messages.
    let mut fill = |store: &mut Store| {
        let count = iter::repeat_with(|| {
            let has_room = store.room() == Room::Enough;
            has_room.then(|| store.apply(entries.next().unwrap()).unwrap())
        });
        let count = count.take_while(Option::is_some).count();
        assert!((22..32).contains(&count), "{count}");
    };
    fill(&mut store);
    assert_eq!(store.room(), Room::Low);
    let checkpoint = store.checkpoint().unwrap().unwrap();
    fill(&mut store);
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
fn what_was_deleted_leaves_room_for_new_rows() {
    let mut world = world(stranger, Limits::NONE);
    let program = |boundary, number: u64| Command::PutProgram {
        boundary,
        name: Name(number.to_string()),
        build: build(1),
        text: noise(number, 200_000),
    };
    let disk = SimulatedDisk::default();
    let mut store = open(&disk, RecordNumber(0), &[]).unwrap();
    let mut unused = Vec::new();
    for boundary in [ROOM, HOME] {
        for number in 0..20 {
            world.command(program(boundary, number)).unwrap();
        }
        follow(&mut store, &world.state.entries());
        unused.push(store.unused().measure().unwrap());
        if boundary == ROOM {
            let change = BoundaryChange::Delete;
            world
                .command(Command::Boundary {
                    id: boundary,
                    change,
                })
                .unwrap();
            // The checkpoint before keeps its pages through the next one.
            for _ in 0..2 {
                world.passes(Millis(1_000));
                follow(&mut store, &world.state.entries());
            }
            unused.push(store.unused().measure().unwrap());
        }
    }
    let [full, empty, again] = unused[..] else {
        unreachable!("it was measured three times");
    };
    // Some of the 4 MB may go back to the disk.
    assert!(empty > full + 2_000_000, "{unused:?}");
    assert!(again < full + 500_000, "{unused:?}");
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
    let log = Log {
        id: 7,
        trimmed: RecordNumber(0),
        last: last(&entries),
    };
    // Without a cache it has to read from the disk.
    let memory = Memory { cache: 0, ..PLENTY };
    let mut store = Store::open_simulated(&disk, log, memory).unwrap();
    disk.cut_power_after(disk.operations());
    let mut rest = entries[30..59].iter();
    assert!(rest.any(|entry| store.apply(entry.clone()).is_err()));
    is_over(&mut store);
}

/// Text that takes up as much on disk as it is long.
fn noise(seed: u64, bytes: usize) -> Vec<u8> {
    let mut dice = Dice(seed);
    let bytes = iter::repeat_with(|| dice.roll(1 << 8).to_le_bytes()[0]).take(bytes);
    bytes.collect()
}

/// Applies what the store doesn't have yet, up to a checkpoint.
fn follow(store: &mut Store, entries: &[Entry]) {
    let applied = store.applied();
    let new = entries.iter().filter(|entry| entry.number > applied);
    apply(store, &new.cloned().collect::<Vec<_>>());
    checkpoint(store).unwrap();
}
