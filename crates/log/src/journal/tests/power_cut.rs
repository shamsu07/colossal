use super::*;

/// An entry that spans a few sectors, and holds the mark of another journal, as an agent might
/// write one to pass for ours.
pub(super) fn wide(index: u64) -> Entry {
    let mut entry = entry(index, 1);
    entry.data.extend(mark(1, 0, 0));
    entry.data.resize(1200, 7);
    entry
}

/// Zeros the sector at `at` as far as `start`, before which a synced batch ends in it.
pub(super) fn unwrite(bytes: &mut [u8], at: usize, start: usize) {
    bytes[at.max(start)..at + 512].fill(0);
}

#[test]
fn a_power_cut_costs_only_the_batch_that_was_not_synced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    journal
        .write(0, vec![Write::Entries(vec![wide(1)])])
        .unwrap();
    journal.sync().unwrap();
    let start = usize::try_from(journal.len).unwrap().next_multiple_of(PAGE);
    let batch: Vec<_> = (2..=4).map(wide).collect();
    journal.write(0, vec![Write::Entries(batch)]).unwrap();
    let end = usize::try_from(journal.len).unwrap();
    drop(journal);
    let whole = fs::read(&path).unwrap();
    assert!(whole.len() > end, "zeros follow the frames");

    let sectors: Vec<_> = (start / 512 * 512..end).step_by(512).collect();
    for (nth, &lost) in sectors.iter().enumerate() {
        // The disk can write a batch's sectors in any order, so lose one, or all from one on.
        for last in [nth, sectors.len() - 1] {
            let mut bytes = whole.clone();
            for &sector in &sectors[nth..=last] {
                unwrite(&mut bytes, sector, start);
            }
            fs::write(&path, bytes).unwrap();
            let (mut journal, saved) = Journal::open(&path).unwrap();
            let entries = &saved[&0].entries;
            assert!((1..4).contains(&entries.len()), "sector {lost}");
            assert!(
                entries
                    .iter()
                    .eq(&(1..).map(wide).take(entries.len()).collect::<Vec<_>>())
            );

            // What the crash left of the batch must not follow what comes next.
            let rest = usize::try_from(journal.len).unwrap();
            assert!(
                fs::read(&path).unwrap()[rest..]
                    .iter()
                    .all(|&byte| byte == 0)
            );
            let next = entries.len() as u64 + 1;
            journal
                .write(0, vec![self::entries(next..=next, 2)])
                .unwrap();
            drop(journal);
            let (_, saved) = Journal::open(&path).unwrap();
            assert_eq!(saved[&0].entries.len() as u64, next);
            assert_eq!(saved[&0].entries.last(), Some(&entry(next, 2)));
        }
    }
}

#[test]
fn a_sector_lost_after_its_sync_is_damage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let start = usize::try_from(journal.len).unwrap().next_multiple_of(PAGE);
    journal
        .write(0, vec![Write::Entries(vec![wide(1), wide(2)])])
        .unwrap();
    journal.sync().unwrap();
    let end = usize::try_from(journal.len).unwrap();
    journal.write(0, vec![entries(3..=3, 1)]).unwrap();
    drop(journal);
    let whole = fs::read(&path).unwrap();
    for sector in (start / 512 * 512..end / 512 * 512).step_by(512) {
        let mut bytes = whole.clone();
        unwrite(&mut bytes, sector, start);
        fs::write(&path, &bytes).unwrap();
        assert!(
            matches!(Journal::open(&path), Err(Error::Corrupt(_))),
            "sector {sector}"
        );
        assert!(fs::read(&path).unwrap() == bytes, "kept for repair");
        assert!(history(&path, 3, 0, |_| Ok::<_, Error>(())).is_err());
    }
}

#[test]
fn damage_to_the_last_batch_is_no_power_cut() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    journal.write(0, vec![entries(1..=1, 1)]).unwrap();
    let start = usize::try_from(journal.len).unwrap().next_multiple_of(PAGE);
    journal.write(0, vec![entries(2..=2, 1)]).unwrap();
    let end = usize::try_from(journal.len).unwrap();
    drop(journal);
    let mut whole = fs::read(&path).unwrap();
    whole.truncate(end.next_multiple_of(PAGE));
    for offset in start..end {
        let mut bytes = whole.clone();
        bytes[offset] ^= 1;
        fs::write(&path, &bytes).unwrap();
        assert!(
            matches!(Journal::open(&path), Err(Error::Corrupt(_))),
            "byte {}",
            offset - start
        );
    }
}

#[test]
fn a_sector_lost_where_no_batch_follows_is_damage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let batch = (1..=9).map(wide).collect();
    journal.write(0, vec![Write::Entries(batch)]).unwrap();
    journal.rewrite().unwrap();
    // A build that wrote no marks left the same frames without the one at the end.
    let mut unmarked = journal.header.clone();
    for index in 1..=9 {
        journal.frame(&mut unmarked, ENTRY, 0, &wide(index));
    }
    drop(journal);
    let rewritten = fs::read(&path).unwrap();
    for mut bytes in [rewritten, unmarked.clone()] {
        bytes[2048..2560].fill(0);
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(Journal::open(&path), Err(Error::Corrupt(_))));
        assert!(fs::read(&path).unwrap() == bytes, "kept for repair");
    }

    // Opening a whole one marks it, before a batch that could be torn.
    fs::write(&path, &unmarked).unwrap();
    let journal = open(&path);
    assert_eq!(journal.len, (unmarked.len() + mark(0, 0, 0).len()) as u64);
    drop(journal);
    assert_eq!(saved(&path, 0).entries.len(), 9);
}

#[test]
fn a_write_cut_short_at_the_end_of_the_file_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    journal.write(0, vec![entries(1..=2, 1)]).unwrap();
    journal.file.set_len(journal.len - 1).unwrap();
    drop(journal);
    assert!(
        history(&path, 3, 0, |_| Ok::<_, Error>(())).is_err(),
        "never repairs"
    );

    let mut journal = open(&path);
    assert_eq!(saved(&path, 0).entries, [entry(1, 1)]);
    journal.write(0, vec![entries(2..=2, 2)]).unwrap();
    assert_eq!(saved(&path, 0).entries, [entry(1, 1), entry(2, 2)]);
}
