//! Stopped-node maintenance through the operator COLOSSAL.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use colossal::{
    AgentId, Cluster, Error, Node, Reply, Request, RequestId, Template, Workers, backup, restore,
};

use super::{COLOSSAL, TENANT, WORKER, tally};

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
        let output = Command::new(COLOSSAL)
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
    let manifest = copy.join("backup.sha256");
    let good = fs::read(&manifest).unwrap();
    let mut newer = good.clone();
    newer[7] = 2;
    fs::write(&manifest, newer).unwrap();
    assert!(matches!(
        restore(&copy, &target),
        Err(Error::Unsupported(_))
    ));
    assert!(!target.exists());
    fs::write(manifest, good).unwrap();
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
