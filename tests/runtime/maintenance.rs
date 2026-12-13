//! Stopped-node maintenance through the operator CLI.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use colossal::{
    AgentId, Cluster, Node, Reply, Request, RequestId, Template, Workers, backup, restore,
};
use prost::Message;
use raft::eraftpb::{ConfState, Entry, HardState, Snapshot, SnapshotMetadata};
use redb::{Database, TableDefinition};

use super::{TENANT, WORKER, tally};

const CLI: &str = env!("CARGO_BIN_EXE_colossal");
const AGENT: AgentId = AgentId(1);
const ARCHIVE: &str = "journal.archive/0/00000000000000000001";

fn open(dir: &Path, depth: u8) -> Node {
    let cluster = Cluster {
        nodes: BTreeMap::from([(1, ([127, 0, 0, 1], 0).into())]),
        depth,
    };
    let mut node = Node::open(dir, 1, cluster).unwrap();
    node.add(AGENT, TENANT, &Template::new(&tally())).unwrap();
    for _ in 0..24 {
        node.tick().unwrap();
        assert!(node.propose().unwrap().is_empty());
    }
    node
}

fn send(node: &mut Node, request: u128, event: &[u8]) {
    node.receive(
        1,
        Request::Send {
            request: RequestId(request),
            agent: AGENT,
            event: event.to_vec(),
        },
    )
    .unwrap();
    node.propose().unwrap();
    assert_eq!(node.take_replies(), [(1, Reply::Done)]);
    let mut workers = Workers::new(Path::new(WORKER));
    for job in node.take_jobs().unwrap() {
        node.finish(workers.run(job).unwrap());
    }
    node.propose().unwrap();
}

#[test]
fn a_backup_keeps_every_store_archive_and_retry_key() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let copy = root.path().join("backup");
    let target = root.path().join("restored");
    let mut node = open(&source, 1);
    assert!(backup(&source, &copy).is_err(), "writer holds the lock");
    assert!(!copy.exists());
    let event = vec![1; 540 << 10];
    send(&mut node, 9, &event);
    send(&mut node, 10, &event);
    assert_eq!(node.state(AGENT).unwrap()["tally"], "xx");
    drop(node);
    fs::write(source.join("unrelated"), b"do not copy").unwrap();

    for (cmd, from, to) in [("backup", &source, &copy), ("restore", &copy, &target)] {
        let output = Command::new(CLI)
            .arg(cmd)
            .arg(from)
            .arg(to)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(!to.join("unrelated").exists());
    }
    assert!(target.join(ARCHIVE).exists());
    for name in ["journal", "partition-0.store", "partition-1.store", ARCHIVE] {
        assert_eq!(
            fs::read(source.join(name)).unwrap(),
            fs::read(target.join(name)).unwrap()
        );
    }
    assert!(restore(&copy, &target).is_err());
    let mut restored = open(&target, 1);
    send(&mut restored, 10, &event);
    assert_eq!(restored.state(AGENT).unwrap()["tally"], "xx");
    send(&mut restored, 11, b"next");
    assert_eq!(restored.state(AGENT).unwrap()["tally"], "xxx");
}

#[test]
fn overlapping_archive_segments_recover_only_when_their_bytes_agree() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let copy = root.path().join("backup");
    let target = root.path().join("restored");
    let mut node = open(&source, 0);
    for request in 1..=2 {
        send(&mut node, request, &vec![1; 540 << 10]);
    }
    drop(node);

    // The first compaction covered entry 1. A later append to that segment
    // preceded its WAL compaction. Restart archived the same suffix from 2.
    let first = source.join(ARCHIVE);
    let second = first.with_file_name("00000000000000000002");
    let mut bytes = fs::read(&first).unwrap();
    let length = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    let after_one = 16 + usize::try_from(length).unwrap();
    assert!(after_one < bytes.len());
    fs::write(second, &bytes[after_one..]).unwrap();
    backup(&source, &copy).unwrap();
    restore(&copy, &target).unwrap();
    assert_eq!(open(&target, 0).state(AGENT).unwrap()["tally"], "xx");

    bytes.pop();
    fs::write(&first, &bytes).unwrap();
    backup(&source, &root.path().join("torn")).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&first, &bytes).unwrap();
    assert!(backup(&source, &root.path().join("conflict")).is_err());
}

#[test]
fn damaged_or_incomplete_copies_never_publish() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let copy = root.path().join("backup");
    let target = root.path().join("restored");
    let mut node = open(&source, 0);
    for request in 1..=2 {
        send(&mut node, request, &vec![1; 540 << 10]);
    }
    drop(node);
    backup(&source, &copy).unwrap();
    for name in [
        "backup.sha256",
        "journal.backup",
        "partition-0.store",
        ARCHIVE,
    ] {
        let file = copy.join(name);
        let good = fs::read(&file).unwrap();
        let mut damaged = good.clone();
        *damaged.last_mut().unwrap() ^= 1;
        fs::write(&file, &damaged).unwrap();
        assert!(restore(&copy, &target).is_err(), "{name}");
        assert!(!target.exists());
        fs::write(file, good).unwrap();
    }
    fs::remove_file(copy.join(ARCHIVE)).unwrap();
    assert!(restore(&copy, &target).is_err());
    symlink(source.join(ARCHIVE), copy.join(ARCHIVE)).unwrap();
    assert!(restore(&copy, &target).is_err());
    let mut journal = fs::read(source.join("journal")).unwrap();
    journal.push(7);
    fs::write(source.join("journal"), &journal).unwrap();
    assert!(backup(&source, &target).is_err());
    assert_eq!(fs::read(source.join("journal")).unwrap(), journal);
    assert!(!target.exists());
}

// The pre-shared-WAL writer used crc32(length || protobuf), then length, then protobuf.
fn frame(message: &impl Message) -> Vec<u8> {
    let mut bytes = (message.encoded_len() as u64).to_le_bytes().to_vec();
    message.encode(&mut bytes).unwrap();
    [crc32fast::hash(&bytes).to_le_bytes().as_slice(), &bytes].concat()
}

fn legacy(dir: &Path, voters: Vec<u64>, value: &str) {
    let archive = dir.join("partition-0.archive");
    fs::create_dir_all(&archive).unwrap();
    // A keyed input followed by a step that wrote tally=x. Encode without the current writer.
    let mut input = vec![5];
    input.extend(91_u128.to_le_bytes());
    input.extend(1_u64.to_le_bytes());
    input.extend(3_u64.to_le_bytes());
    input.extend(b"one");
    let mut step = vec![1];
    step.extend(1_u64.to_le_bytes());
    step.extend([0; 41]);
    step.extend([1, 0]);
    step.extend(5_u64.to_le_bytes());
    step.extend(b"tally");
    step.extend(1_u64.to_le_bytes());
    step.extend(b"x");
    let entry = |index, record: Vec<u8>| {
        let mut data = (record.len() as u64).to_le_bytes().to_vec();
        data.extend(record);
        frame(&Entry {
            term: 1,
            index,
            data,
            ..Entry::default()
        })
    };
    fs::write(archive.join("00000000000000000001"), entry(1, input)).unwrap();
    let mut log = frame(&Snapshot {
        metadata: Some(SnapshotMetadata {
            index: 1,
            term: 1,
            conf_state: Some(ConfState::from((voters, vec![]))),
        }),
        ..Snapshot::default()
    });
    log.extend(entry(2, step));
    fs::write(dir.join("partition-0"), log).unwrap();
    fs::write(
        dir.join("partition-0.state"),
        HardState {
            term: 1,
            vote: 1,
            commit: 0,
        }
        .encode_to_vec(),
    )
    .unwrap();
    let db = Database::create(dir.join("partition-0.store")).unwrap();
    let tx = db.begin_write().unwrap();
    let state: TableDefinition<(u64, &str), &str> = TableDefinition::new("state");
    tx.open_table(state)
        .unwrap()
        .insert((1, "tally"), value)
        .unwrap();
    tx.commit().unwrap();
}

#[test]
fn legacy_import_requires_single_voter_history_and_reproduced_state() {
    let root = tempfile::tempdir().unwrap();
    let wasm = root.path().join("tally.wasm");
    fs::write(&wasm, tally()).unwrap();
    let imported = root.path().join("imported");
    for (id, voters, value) in [
        (1, vec![1, 2, 3], "x"),
        (2, vec![1], "y"),
        (3, vec![1], "x"),
    ] {
        let source = root.path().join(format!("old-{id}"));
        legacy(&source, voters, value);
        let before = fs::read(source.join("partition-0.store")).unwrap();
        let output = Command::new(CLI)
            .arg("migrate-single")
            .arg(&source)
            .arg(&imported)
            .args(["1", "0"])
            .arg(format!("1:1:{}", wasm.display()))
            .output()
            .unwrap();
        assert_eq!(output.status.success(), id == 3, "{output:?}");
        assert_eq!(imported.exists(), id == 3);
        assert_eq!(fs::read(source.join("partition-0.store")).unwrap(), before);
        assert!(!source.join("journal").exists());
    }
    // The old HardState persisted commit zero. A small import never compacts,
    // so the final election must persist its own confirmed commit for replay.
    let copy = root.path().join("backup");
    let restored = root.path().join("restored");
    backup(&imported, &copy).unwrap();
    restore(&copy, &restored).unwrap();
    let replayed = Command::new(CLI)
        .arg("replay")
        .arg(restored.join("journal"))
        .arg("0")
        .arg(format!("1:1:{}", wasm.display()))
        .output()
        .unwrap();
    assert!(replayed.status.success(), "{replayed:?}");
    let mut node = open(&restored, 0);
    send(&mut node, 91, b"one");
    assert_eq!(node.state(AGENT).unwrap()["tally"], "x");
    send(&mut node, 92, b"another");
    assert_eq!(node.state(AGENT).unwrap()["tally"], "xx");
}
