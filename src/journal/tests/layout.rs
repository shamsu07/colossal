use super::power_cut::{unwrite, wide};
use super::*;

/// An independent fixture. Voter 7, journal 123 and a committed no-op at term 3.
const V3: &[u8] = &[
    0x69, 0x8b, 0xca, 0xa2, 0xf4, 0xbc, 0xd4, 0x64, 0x32, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x43, 0x4f, 0x4c, 0x57, 0x41, 0x4c, 0x00, 0x03, 0x7b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0xb8, 0xca, 0x27, 0xfe, 0xd1, 0x0a, 0x96, 0x4e, 0x0d, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x03, 0x18, 0x01, 0xc5,
    0xcd, 0x02, 0xbc, 0x4c, 0x35, 0xe2, 0xb6, 0x0f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0x03, 0x10, 0x07, 0x18, 0x01,
];
/// The mark that a rewrite ends it with.
const V3_MARK: &[u8] = &[
    0xa1, 0xbd, 0xfe, 0x50, 0x60, 0x5d, 0x32, 0xf3, 0x21, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00,
];

/// The header of the same journal without gaps.
fn v2_header() -> Vec<u8> {
    let mut body = V3[16..66].to_vec();
    body[7] = 2;
    let mut header = Vec::new();
    push_frame(&mut header, &body);
    header
}

/// Appends a mark and `entry` as older builds did, right after what is there. Returns where the
/// entry starts.
fn push_v2_batch(bytes: &mut Vec<u8>, entry: &Entry) -> usize {
    push_frame(
        bytes,
        &[&[MARK][..], &[0; 8], &123_u128.to_le_bytes()].concat(),
    );
    let start = bytes.len();
    push_frame(
        bytes,
        &[&[ENTRY][..], &[0; 8], &entry.encode_to_vec()].concat(),
    );
    start
}

#[test]
fn wal_v3_keeps_its_layout_across_rewrites() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let v2 = [&v2_header(), &V3[66..]].concat();
    for bytes in [V3, &v2] {
        fs::write(&path, bytes).unwrap();
        let (journal, groups) = Journal::open_node(&path, 7, 0, &[7]).unwrap();
        assert_eq!(journal.id(), 123);
        assert_eq!(groups[&0].state.commit, 1);
        assert_eq!(groups[&0].entries[0].term, 3);
        let mut encoded = journal.header.clone();
        journal.frame(&mut encoded, ENTRY, 0, &groups[&0].entries[0]);
        journal.frame(&mut encoded, STATE, 0, &groups[&0].state);
        assert_eq!(encoded, V3);
        drop(journal);
        let rewritten = fs::read(&path).unwrap();
        let rest = rewritten.strip_prefix(V3).unwrap();
        let zeros = rest.strip_prefix(V3_MARK).unwrap();
        assert!(zeros.iter().all(|&byte| byte == 0));
    }

    let mut header = V3[16..66].to_vec();
    header[7] = 4;
    let mut future = Vec::new();
    push_frame(&mut future, &header);
    fs::write(&path, &future).unwrap();
    assert!(matches!(
        Journal::open_node(&path, 7, 0, &[7]),
        Err(Error::Unsupported(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), future);
}

#[test]
fn the_marks_of_an_older_file_tell_a_torn_write_from_damage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut bytes = v2_header();
    let batches = [1, 2].map(|index| push_v2_batch(&mut bytes, &wide(index)));
    let open = |path| Journal::open_node(path, 7, 0, &[7]);
    let [first, second] = batches.map(|start| {
        let mut bytes = bytes.clone();
        unwrite(&mut bytes, start.next_multiple_of(512), start);
        fs::write(&path, bytes).unwrap();
        open(&path).map(|(_, saved)| saved[&0].entries.len())
    });
    assert!(matches!(first, Err(Error::Corrupt(_))));
    assert_eq!(second.unwrap(), 1);
    assert!(fs::read(&path).unwrap().starts_with(&V3[..66]), "rewritten");
}

/// There the zeros up to the next page are no gap between batches.
#[test]
fn the_first_page_of_an_older_files_last_batch_can_be_torn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let mut bytes = v2_header();
    push_v2_batch(&mut bytes, &entry(1, 1));
    let end = bytes.len();
    let mut large = entry(2, 1);
    large.data = vec![7; 2 * PAGE];
    push_v2_batch(&mut bytes, &large);
    bytes[end..PAGE].fill(0);
    fs::write(&path, bytes).unwrap();
    let (_, saved) = Journal::open_node(&path, 7, 0, &[7]).unwrap();
    assert_eq!(saved[&0].entries, [entry(1, 1)]);
}
