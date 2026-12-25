//! Stopped-node maintenance through the operator COLOSSAL.

use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use colossal::{
    AgentId, Client, Cluster, Error, Node, Reply, Request, RequestId, Template, Workers, backup,
    restore,
};

use super::processes::wait_for;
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
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn a_node_without_its_oldest_history_recovers_but_cannot_replay() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let copy = root.path().join("backup");
    let target = root.path().join("restored");
    let wasm = root.path().join("tally.wasm");
    fs::write(&wasm, tally()).unwrap();
    let agent = format!("1:1:{}", wasm.display());
    let event = vec![1; 540 << 10];
    let mut node = open(&source, 0);
    send(&mut node, 1, &event);
    send(&mut node, 2, &event);
    drop(node);
    assert!(source.join(ARCHIVE).exists());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let mut server = Command::new(COLOSSAL)
        .arg("node")
        .arg(&source)
        .args(["1", "0", &format!("1={address}"), "--keep-history", "0"])
        .arg(&agent)
        .spawn()
        .unwrap();
    let served = std::panic::catch_unwind(|| {
        let mut client = Client::new(Cluster {
            nodes: [(1, address)].into(),
            depth: 0,
        });
        client.send(AGENT, &event).unwrap();
        client.send(AGENT, &event).unwrap();
        wait_for(&mut client, AGENT, 4);
        let deadline = Instant::now() + Duration::from_secs(10);
        while source.join(ARCHIVE).exists() {
            assert!(Instant::now() < deadline, "the first segment stays");
            thread::sleep(Duration::from_millis(10));
        }
    });
    let _ = server.kill();
    server.wait().unwrap();
    served.unwrap();
    // The kill may have cut the last write short, which only an opening repairs.
    drop(open(&source, 0));

    let run = |command: &mut Command| {
        let output = command.output().unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
        )
    };
    let (code, said) = run(Command::new(COLOSSAL).arg("backup").args([&source, &copy]));
    assert_eq!(code, Some(0));
    assert!(
        said.starts_with("partition 0: history kept from entry "),
        "{said}"
    );
    restore(&copy, &target).unwrap();
    let journal = target.join("journal");
    let mut replay = Command::new(COLOSSAL);
    let (code, said) = run(replay.arg("replay").arg(journal).args(["0", &agent]));
    assert_eq!(code, Some(1));
    assert!(said.contains("ran 0 steps again from 0 entries"), "{said}");
    assert!(said.contains("the history lacks entry 1,"), "{said}");

    let mut restored = open(&target, 0);
    send(&mut restored, 3, b"next");
    assert_eq!(restored.state(AGENT).unwrap()["tally"], "xxxxx");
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
