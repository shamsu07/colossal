use raft::eraftpb::SnapshotMetadata;

use super::*;

mod append;
mod layout;
mod next;
mod power_cut;
mod random;

pub(super) fn entry(index: u64, term: u64) -> Entry {
    Entry {
        index,
        term,
        data: format!("entry {index} of term {term}").into_bytes(),
        ..Entry::default()
    }
}

pub(super) fn entries(range: std::ops::RangeInclusive<u64>, term: u64) -> Write {
    Write::Entries(range.map(|index| entry(index, term)).collect())
}

/// Archives the entries as the journal's caller must, and trims them.
pub(super) fn compact(
    archive: &mut Archive,
    range: std::ops::RangeInclusive<u64>,
    term: u64,
) -> Write {
    let metadata = snapshot(*range.end()).take_metadata();
    let trimmed: Vec<_> = range.map(|index| entry(index, term)).collect();
    archive.append(&trimmed).unwrap();
    Write::Compact(metadata)
}

pub(super) fn snapshot(index: u64) -> Snapshot {
    Snapshot {
        data: format!("the state through entry {index}").into_bytes(),
        metadata: Some(SnapshotMetadata {
            index,
            term: 1,
            ..SnapshotMetadata::default()
        }),
    }
}

pub(super) fn open(path: &Path) -> Journal {
    Journal::open(path).unwrap().0
}

/// What the journal at `path` holds of group `id`.
fn saved(path: &Path, id: u64) -> Saved {
    parse(&fs::read(path).unwrap())
        .unwrap()
        .groups
        .remove(&id)
        .unwrap_or_default()
        .0
}

/// The indexes of the entries in group 0's history, and where it has a gap.
pub(super) fn indexes(path: &Path) -> (Vec<u64>, Option<u64>) {
    let mut indexes = Vec::new();
    let gap = history(path, 3, 0, |entry| {
        indexes.push(entry.index);
        Ok::<_, Error>(())
    })
    .unwrap()
    .gap;
    (indexes, gap)
}

#[test]
fn groups_come_back_apart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let state = HardState {
        term: 3,
        vote: 2,
        commit: 1,
    };
    journal.write(0, vec![entries(1..=2, 1)]).unwrap();
    journal.write(7, vec![entries(1..=1, 2)]).unwrap();
    journal.write(0, vec![Write::State(state.clone())]).unwrap();
    journal.write(7, vec![entries(2..=2, 2)]).unwrap();
    journal.sync().unwrap();
    drop(journal);

    let (_, saved) = Journal::open(&path).unwrap();
    assert_eq!(saved.keys().collect::<Vec<_>>(), [&0, &7]);
    assert_eq!(saved[&0].entries, [entry(1, 1), entry(2, 1)]);
    assert_eq!(saved[&0].state, state);
    assert_eq!(saved[&7].entries, [entry(1, 2), entry(2, 2)]);
    assert_eq!(saved[&7].state, HardState::default());
}

#[test]
fn shared_appends_keep_offsets_across_flushes_and_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    journal.sample = Some(JournalSample::default());
    let mut large = entry(2, 2);
    large.data = vec![7; 64 << 10];
    let mut archive = journal.archive(0);
    let start = journal.len;
    journal
        .write_batch([
            (0, vec![entries(1..=2, 1)]),
            (7, vec![entries(1..=1, 2)]),
            (0, vec![compact(&mut archive, 1..=1, 1), entries(3..=3, 1)]),
            (7, vec![Write::Entries(vec![large.clone(), entry(3, 2)])]),
            (0, vec![entries(4..=4, 1)]),
        ])
        .unwrap();
    journal.sync().unwrap();
    let sample = journal.sample.as_ref().unwrap();
    assert_eq!(
        (sample.appends, sample.compactions, sample.syncs),
        (1, 1, 1)
    );
    assert_eq!(sample.bytes, journal.len - start);
    assert_eq!(indexes(&path), (vec![1, 2, 3, 4], None));
    journal.rewrite().unwrap();
    drop(journal);
    let (_, saved) = Journal::open(&path).unwrap();
    assert_eq!(saved[&0].snapshot, stored(snapshot(1).take_metadata()));
    assert_eq!(saved[&0].entries, [entry(2, 1), entry(3, 1), entry(4, 1)]);
    assert_eq!(saved[&7].entries, [entry(1, 2), large, entry(3, 2)]);
}

#[test]
fn a_torn_shared_append_recovers_only_complete_frames() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let state = HardState {
        term: 2,
        vote: 1,
        commit: 1,
    };
    journal
        .write_batch([
            (0, vec![entries(1..=1, 1)]),
            (7, vec![entries(1..=1, 2), Write::State(state)]),
        ])
        .unwrap();
    journal.file.set_len(journal.len - 1).unwrap();
    drop(journal);
    let (_, saved) = Journal::open(&path).unwrap();
    assert_eq!(saved[&0].entries, [entry(1, 1)]);
    assert_eq!(saved[&7].entries, [entry(1, 2)]);
    assert_eq!(saved[&7].state, HardState::default());
}

#[test]
fn a_checksum_failure_preserves_the_file_for_repair() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let start = journal.header.len();
    journal.write(0, vec![entries(1..=2, 1)]).unwrap();
    journal.write(7, vec![entries(1..=1, 2)]).unwrap();
    journal.sync().unwrap();
    let end = usize::try_from(journal.len).unwrap();
    drop(journal);
    let bytes = fs::read(&path).unwrap();
    // The header, length guard, CRC, length (including its most significant byte), body,
    // and final frame must all fail closed.
    for offset in [16, start, start + 4, start + 15, start + 16, end - 1] {
        let mut damaged = bytes.clone();
        damaged[offset] ^= 1;
        fs::write(&path, &damaged).unwrap();
        assert!(
            matches!(Journal::open(&path), Err(Error::Corrupt(_))),
            "{offset}"
        );
        assert!(fs::read(&path).unwrap() == damaged, "{offset}");
        assert!(history(&path, 3, 0, |_| Ok::<_, Error>(())).is_err());
    }
}

#[test]
fn a_missing_log_cannot_reset_existing_state() {
    for previous in [
        "partition-0",
        "partition-0.store",
        ".colossal-abcd-0.ready",
        ".colossal-abcd-0.receiving",
        "journal.archive",
        "journal.store",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        fs::write(dir.path().join(previous), b"old state").unwrap();
        assert!(history(&path, 3, 0, |_| Ok::<_, Error>(())).is_err());
        assert!(matches!(Journal::open(&path), Err(Error::Corrupt(_))));
        assert!(!path.exists());
    }
}

#[test]
fn the_header_binds_the_owner_and_partition_across_rewrites() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let open = |prefix| Journal::open_partition(&path, 2, 3, prefix, &[1, 2]);
    let mut journal = open(5).unwrap().0;
    let id = journal.id();
    assert!(open(5).is_err(), "only one writer");
    journal.write(5, vec![Write::Restore(snapshot(7))]).unwrap();
    journal.rewrite().unwrap();
    assert!(open(5).is_err(), "new file must stay locked");
    drop(journal);
    assert!(open(6).is_err());
    assert!(Journal::open_node(&path, 2, 3, &[1, 2]).is_err());
    assert!(Journal::open_partition(&path, 2, 4, 5, &[1, 2]).is_err());
    assert!(Journal::open_partition(&path, 2, 3, 5, &[2]).is_err());
    assert!(Journal::open_partition(&path, 1, 3, 5, &[1, 2]).is_err());
    assert!(history(&path, 3, 6, |_| Ok::<_, Error>(())).is_err());
    let (journal, _) = Journal::open_partition(&path, 2, 3, 5, &[2, 1]).unwrap();
    assert_eq!(journal.id(), id);
    assert_eq!(
        journal.store_range(5),
        (0, 7),
        "a peer snapshot includes state"
    );
}

#[test]
fn a_streamed_checkpoint_is_required_before_and_after_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    journal
        .write(0, vec![Write::Install(snapshot(9).take_metadata())])
        .unwrap();
    journal.sync().unwrap();
    assert_eq!(journal.store_range(0), (9, 9));
    drop(journal);
    let mut journal = open(&path);
    assert_eq!(journal.store_range(0), (9, 9));
    journal.rewrite().unwrap();
    drop(journal);
    assert_eq!(open(&path).store_range(0), (9, 9));
}

#[test]
fn appends_overwrite_zeros_until_they_run_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let size = || path.metadata().unwrap().len();
    let reserved = size();
    assert_eq!(reserved, grown(&journal));
    journal.write(0, vec![entries(1..=2, 1)]).unwrap();
    journal.sync().unwrap();
    assert_eq!(size(), reserved);
    drop(journal);

    // A node that was killed goes on in the space it has.
    let mut journal = open(&path);
    journal.write(0, vec![entries(3..=3, 1)]).unwrap();
    journal.sync().unwrap();
    assert_eq!(size(), reserved);
    for index in 4..=5 {
        let mut large = entry(index, 1);
        large.data = vec![1; RESERVE];
        journal.write(0, vec![Write::Entries(vec![large])]).unwrap();
        journal.sync().unwrap();
        assert_eq!(size(), grown(&journal));
        journal.rewrite().unwrap();
        assert_eq!(size(), grown(&journal));
    }
    drop(journal);
    assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));
}

/// How long the file is once it has grown to have room after its frames.
fn grown(journal: &Journal) -> u64 {
    journal.len.next_multiple_of(PAGE as u64) + RESERVE as u64
}

/// Where the file's zeros begin.
fn end(path: &Path) -> u64 {
    let bytes = fs::read(path).unwrap();
    parse(&bytes).unwrap().len
}

#[test]
fn overwritten_entries_stay_gone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    journal.write(0, vec![entries(1..=3, 1)]).unwrap();
    journal.write(0, vec![entries(2..=2, 2)]).unwrap();

    assert_eq!(saved(&path, 0).entries, [entry(1, 1), entry(2, 2)]);
    assert_eq!(indexes(&path), (vec![1, 2], None));
}

#[test]
fn a_reopen_ignores_a_lingering_duplicate_descriptor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let (journal, _) = Journal::open(&path).unwrap();
    let descriptor = journal.file.try_clone().unwrap();
    assert!(Journal::open(&path).is_err());
    drop(journal);
    Journal::open(&path).unwrap();
    drop(descriptor);
}

#[test]
fn a_compacted_log_starts_from_its_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let mut archive = journal.archive(0);
    journal.write(0, vec![entries(1..=5, 1)]).unwrap();
    journal
        .write(0, vec![compact(&mut archive, 1..=3, 1)])
        .unwrap();
    journal.write(0, vec![entries(5..=6, 2)]).unwrap();

    let Saved {
        snapshot: kept,
        entries,
        stored: held,
        ..
    } = saved(&path, 0);
    assert_eq!(kept, stored(snapshot(3).take_metadata()));
    assert!(held);
    assert_eq!(entries, [entry(4, 1), entry(5, 2), entry(6, 2)]);

    // Compacting again, through the last entry, leaves only the snapshot.
    drop(journal);
    let mut journal = open(&path);
    journal
        .write(0, vec![Write::Compact(snapshot(6).take_metadata())])
        .unwrap();
    let saved = saved(&path, 0);
    let kept = stored(snapshot(6).take_metadata());
    assert_eq!((saved.snapshot, saved.entries), (kept, Vec::new()));
}

#[test]
fn an_older_files_compaction_keeps_the_data_it_holds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    journal.write(0, vec![entries(1..=2, 1)]).unwrap();
    let mut frames = Vec::new();
    journal.frame(&mut frames, COMPACT, 0, &snapshot(1));
    journal.file.write_all_at(&frames, journal.len).unwrap();
    let saved = saved(&path, 0);
    assert_eq!((saved.snapshot, saved.stored), (snapshot(1), false));
}

#[test]
fn a_restored_snapshot_replaces_the_whole_log() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    journal.write(0, vec![entries(1..=2, 1)]).unwrap();
    journal.write(0, vec![Write::Restore(snapshot(9))]).unwrap();
    let saved_now = saved(&path, 0);
    assert_eq!(
        (saved_now.snapshot, saved_now.entries),
        (snapshot(9), Vec::new())
    );
    journal.write(0, vec![entries(10..=10, 2)]).unwrap();

    let saved = saved(&path, 0);
    assert!(!saved.stored);
    assert_eq!(
        (saved.snapshot, saved.entries),
        (snapshot(9), vec![entry(10, 2)])
    );
}

#[test]
fn compacting_archives_what_it_trims() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let mut archive = journal.archive(0);
    let mut other = journal.archive(3);
    journal.write(0, vec![entries(1..=5, 1)]).unwrap();
    journal.write(3, vec![entries(1..=2, 1)]).unwrap();
    journal
        .write(0, vec![compact(&mut archive, 1..=2, 1)])
        .unwrap();
    journal
        .write(0, vec![compact(&mut archive, 3..=3, 1)])
        .unwrap();
    journal
        .write(3, vec![compact(&mut other, 1..=2, 1)])
        .unwrap();
    // A full segment is followed by a new one.
    archive.fill_segment();
    journal
        .write(0, vec![compact(&mut archive, 4..=4, 1)])
        .unwrap();
    let dirs = path.with_extension("archive");
    assert_eq!(fs::read_dir(dirs.join("0")).unwrap().count(), 2);
    assert_eq!(fs::read_dir(dirs.join("3")).unwrap().count(), 1);
    assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5], None));

    // A crash leaves half a frame at the end of the segment, and the next opening starts
    // another.
    let segment = dirs.join("0").join(format!("{:020}", 4));
    let mut next = Vec::new();
    push_frame(&mut next, &entry(5, 1).encode_to_vec());
    OpenOptions::new()
        .append(true)
        .open(&segment)
        .unwrap()
        .write_all(&next[..10])
        .unwrap();
    drop(journal);
    let mut journal = open(&path);
    let mut archive = journal.archive(0);
    journal.write(0, vec![entries(6..=6, 1)]).unwrap();
    journal
        .write(0, vec![compact(&mut archive, 5..=5, 1)])
        .unwrap();
    assert_eq!(indexes(&path), (vec![1, 2, 3, 4, 5, 6], None));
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

#[test]
fn a_journal_that_failed_to_write_stops() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    journal.write(0, vec![entries(1..=2, 1)]).unwrap();
    journal.fail_next_write();
    let batch = || [(0, vec![entries(3..=3, 1)]), (7, vec![entries(1..=1, 1)])];
    assert!(matches!(journal.write_batch(batch()), Err(Error::Io(_))));
    assert_eq!(saved(&path, 0).entries, [entry(1, 1), entry(2, 1)]);
    assert!(saved(&path, 7).entries.is_empty());
    assert!(matches!(journal.write_batch(batch()), Err(Error::Stopped)));
    assert!(matches!(journal.sync(), Err(Error::Stopped)));
}
