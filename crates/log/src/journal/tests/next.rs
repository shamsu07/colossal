use std::os::unix::fs::MetadataExt as _;

use super::*;

/// Entry `index`, which takes more than a quarter of the zeros a file grows by.
fn large(index: u64) -> Write {
    let mut entry = entry(index, 1);
    entry.data = vec![7; RESERVE / 4];
    Write::Entries(vec![entry])
}

/// Replaces entry 1 until the file has no zeros left, and syncs.
fn use_up_zeros(journal: &mut Journal) {
    while journal.len <= journal.reserved {
        journal.write(0, vec![large(1)]).unwrap();
    }
    journal.sync().unwrap();
}

/// Skips to the end of the zeros, which the disk would take a second to write.
fn ready(mut next: Next) -> Next {
    next.extend().unwrap();
    next.len = MIN_REWRITE;
    next.file.as_ref().unwrap().set_len(next.len).unwrap();
    assert!(next.is_ready());
    next
}

#[test]
fn a_journal_out_of_zeros_moves_to_the_next_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let next = path.with_extension("next");
    let mut journal = open(&path);
    assert!(journal.start_next().is_none(), "nothing to prepare for yet");
    use_up_zeros(&mut journal);
    let size = path.metadata().unwrap().len();
    assert_eq!(size, grown(&journal), "grows without one");

    // A crash left frames there, which the first piece clears away.
    fs::copy(&path, &next).unwrap();
    let mut preparing = journal.start_next().unwrap();
    assert!(journal.start_next().is_none());
    preparing.extend().unwrap();
    assert!(!preparing.is_ready());
    let zeros = fs::read(&next).unwrap();
    assert_eq!(zeros.len() as u64, preparing.len);
    assert!(zeros.iter().all(|&byte| byte == 0));

    let preparing = ready(preparing);
    let inode = next.metadata().unwrap().ino();
    journal.give_next(preparing);
    journal.write(0, vec![entries(1..=1, 1)]).unwrap();
    journal.sync().unwrap();
    assert_ne!(path.metadata().unwrap().ino(), inode, "zeros are left");
    use_up_zeros(&mut journal);
    assert_eq!(path.metadata().unwrap().ino(), inode);
    assert_eq!(path.metadata().unwrap().len(), MIN_REWRITE);
    assert!(!next.exists());
    assert!(Journal::open(&path).is_err(), "still locked");

    journal.write(0, vec![entries(2..=3, 1)]).unwrap();
    journal.sync().unwrap();
    assert_eq!(path.metadata().unwrap().len(), MIN_REWRITE);
    drop(journal);
    assert_eq!(open(&path).len, end(&path));
    let entries = saved(&path, 0).entries;
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[1..], [entry(2, 1), entry(3, 1)]);
}

#[test]
fn a_mostly_live_journal_grows_and_keeps_the_next_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let mut index = 0;
    let mut fill = |journal: &mut Journal| {
        while journal.len <= journal.reserved {
            index += 1;
            journal.write(0, vec![large(index)]).unwrap();
        }
        journal.sync().unwrap();
        index
    };
    fill(&mut journal);
    let next = journal.start_next().unwrap();
    journal.give_next(ready(next));
    let written = fill(&mut journal);
    let size = path.metadata().unwrap().len();
    assert_eq!(size, grown(&journal));
    assert!(journal.next.is_some());

    // What is live can also be longer than the next file.
    journal.next.as_mut().unwrap().len = 0;
    journal.rewrite().unwrap();
    assert_eq!(journal.reserved, journal.len);
    journal.write(7, vec![entries(1..=1, 1)]).unwrap();
    journal.sync().unwrap();
    drop(journal);
    assert_eq!(saved(&path, 0).entries.len() as u64, written);
    assert_eq!(saved(&path, 7).entries, [entry(1, 1)]);
}

#[test]
fn a_crash_while_moving_to_the_next_file_leaves_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let next = path.with_extension("next");
    let mut journal = open(&path);
    use_up_zeros(&mut journal);
    let preparing = journal.start_next().unwrap();
    journal.give_next(ready(preparing));
    journal.write(0, vec![entries(1..=2, 2)]).unwrap();
    journal.sync().unwrap();
    let old = fs::read(&path).unwrap();
    journal.rewrite().unwrap();
    drop(journal);

    // The live frames had reached the new file, or part of them, but not the rename.
    let new = fs::read(&path).unwrap();
    for cut in [new.len(), 40] {
        fs::write(&path, &old).unwrap();
        fs::write(&next, &new[..cut]).unwrap();
        let (mut journal, saved) = Journal::open(&path).unwrap();
        assert_eq!(saved[&0].entries, [entry(1, 2), entry(2, 2)]);
        let mut preparing = journal.start_next().unwrap();
        preparing.extend().unwrap();
        assert!(fs::read(&next).unwrap().iter().all(|&byte| byte == 0));
    }
    fs::remove_file(&path).unwrap();
    assert!(matches!(Journal::open(&path), Err(Error::Corrupt(_))));
}

#[test]
fn a_rewrite_keeps_what_is_live() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let state = HardState {
        term: 2,
        ..HardState::default()
    };
    let mut archive = journal.archive(0);
    journal.write(0, vec![entries(1..=4, 1)]).unwrap();
    journal.write(5, vec![entries(1..=3, 1)]).unwrap();
    journal
        .write(0, vec![compact(&mut archive, 1..=2, 1)])
        .unwrap();
    journal.write(5, vec![entries(2..=2, 2)]).unwrap();
    journal.write(5, vec![Write::State(state.clone())]).unwrap();
    journal.write(5, vec![Write::State(state.clone())]).unwrap();
    let before = journal.len;
    journal.rewrite().unwrap();
    assert!(journal.len < before);

    // What comes after a rewrite goes after the live frames.
    journal.write(0, vec![entries(5..=5, 1)]).unwrap();
    let id = journal.id();
    drop(journal);
    let (journal, saved) = Journal::open(&path).unwrap();
    assert_eq!(journal.id(), id);
    assert_eq!(journal.store_range(0), (2, 5));
    assert_eq!(saved[&0].snapshot, stored(snapshot(2).take_metadata()));
    assert_eq!(saved[&0].entries, [entry(3, 1), entry(4, 1), entry(5, 1)]);
    assert_eq!(saved[&5].entries, [entry(1, 1), entry(2, 2)]);
    assert_eq!(saved[&5].state, state);
    assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));
}

#[test]
fn a_sync_rewrites_a_file_that_is_mostly_dead() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let big = Entry {
        index: 1,
        data: vec![0; 1 << 20],
        ..Entry::default()
    };
    for _ in 0..33 {
        journal
            .write(0, vec![Write::Entries(vec![big.clone()])])
            .unwrap();
    }
    journal.sync().unwrap();
    assert!(journal.len > 32 << 20, "half a minimum stays");
    for _ in 0..32 {
        journal
            .write(0, vec![Write::Entries(vec![big.clone()])])
            .unwrap();
    }
    journal.sync().unwrap();
    assert!(journal.len < 2 << 20);
    assert_eq!(saved(&path, 0).entries, [big]);
}
