use super::power_cut::wide;
use super::*;

/// Writes two batches at once, of which a power cut keeps those `kept`.
fn power_cut(path: &Path, kept: [bool; 2]) -> usize {
    let mut journal = open(path);
    let mut first = journal.stage([(0, vec![entries(1..=1, 1)])]);
    first.write().unwrap();
    journal.appended(&first);
    let synced = usize::try_from(journal.len).unwrap();
    let batches = [2, 3].map(|index| journal.stage([(0, vec![entries(index..=index, 1)])]));
    for (mut append, kept) in batches.into_iter().zip(kept) {
        if kept {
            append.write().unwrap();
        }
    }
    synced
}

#[test]
fn a_batch_counts_only_after_the_ones_before_it() {
    for kept in [[true, true], [true, false], [false, true], [false, false]] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        power_cut(&path, kept);
        let whole = 1 + kept.iter().take_while(|kept| **kept).count() as u64;
        let (mut journal, saved) = Journal::open(&path).unwrap();
        let expected: Vec<_> = (1..=whole).map(|index| entry(index, 1)).collect();
        assert_eq!(saved[&0].entries, expected, "{kept:?}");

        // What was dropped can't come back behind a later batch.
        let next = whole + 1;
        journal.write(0, vec![entries(next..=next, 2)]).unwrap();
        journal.sync().unwrap();
        drop(journal);
        assert_eq!(open(&path).len, end(&path));
        let entries = super::saved(&path, 0).entries;
        assert_eq!(entries.last(), Some(&entry(next, 2)), "{kept:?}");
        assert_eq!(entries.len() as u64, next);
    }
}

/// The later batch is whole, and only its mark tells that something is missing before it.
#[test]
fn a_batch_that_lost_its_end_takes_the_later_ones_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    let mut first = journal.stage([(0, vec![Write::Entries(vec![wide(1), wide(2)])])]);
    let mut second = journal.stage([(7, vec![entries(1..=1, 1)])]);
    first.write().unwrap();
    second.write().unwrap();
    drop(journal);
    let [first, second] = [first.at, second.at].map(|at| usize::try_from(at).unwrap());
    assert_eq!(second, first + PAGE);
    let mut bytes = fs::read(&path).unwrap();
    bytes[first + 3 * 512..second].fill(0);
    fs::write(&path, bytes).unwrap();
    let (_, saved) = Journal::open(&path).unwrap();
    assert_eq!(saved.keys().collect::<Vec<_>>(), [&0]);
    assert_eq!(saved[&0].entries, [wide(1)]);
}

#[test]
fn any_later_batch_proves_what_was_durable_when_it_was_staged() {
    for kept in [[true, false], [false, true]] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let synced = power_cut(&path, kept);
        let mut bytes = fs::read(&path).unwrap();
        bytes[synced - 100..synced].fill(0);
        fs::write(&path, bytes).unwrap();
        assert!(matches!(Journal::open(&path), Err(Error::Corrupt(_))));
    }
}

#[test]
fn every_batch_starts_on_a_page_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut journal = open(&path);
    for index in 1..=3 {
        let mut large = entry(index, 1);
        large.data = vec![7; PAGE];
        let mut append = journal.stage([(0, vec![Write::Entries(vec![large])])]);
        assert_eq!(append.at, (2 * index - 1) * PAGE as u64);
        assert_eq!(append.bytes.len(), 2 * PAGE);
        append.write().unwrap();
        journal.appended(&append);
        assert_eq!(journal.synced, journal.len);
    }
    drop(journal);
    assert_eq!(open(&path).len, end(&path));
    assert_eq!(saved(&path, 0).entries.len(), 3);
}
