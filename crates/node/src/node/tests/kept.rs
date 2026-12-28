//! What is left on the disks of machines that stopped, and backups of it.

use std::fs;
use std::path::Path;

use colossal_core::testing::{State, assert_same};

use super::*;
use crate::{Kept, back_up};

impl Machines {
    /// The machine stops, and leaves its directory.
    pub(super) fn stop(&mut self, id: u16) -> TempDir {
        self.nodes.remove(&NodeId(id)).unwrap().1
    }
}

/// All rows after so many entries of the log.
pub(super) fn rows_after(history: &[colossal_core::Entry], last: RecordNumber) -> State {
    let mut rows = State::new();
    for entry in history.iter().filter(|entry| entry.number <= last) {
        // Some are refused.
        let _ = colossal_core::apply(&mut rows, entry.clone());
    }
    rows
}

pub(super) fn files(directory: &Path) -> BTreeMap<String, Vec<u8>> {
    let files = fs::read_dir(directory).unwrap().map(|file| file.unwrap());
    let files = files.filter(|file| file.path().is_file()).map(|file| {
        let name = file.file_name().into_string().unwrap();
        (name, fs::read(file.path()).unwrap())
    });
    files.collect()
}

#[test]
fn a_backup_of_one_machine_holds_all_that_it_had_while_the_others_go_on() {
    let mut machines = Machines::new(3);
    machines.begin();
    let applied = machines.node(2).applied();
    let directory = machines.stop(2);
    for nonce in 2..5 {
        assert!(matches!(machines.ask(1, agent(nonce)), Answer::Done(_)));
    }
    let history = machines.node(1).take_history();
    let right = rows_after(&history, applied);
    assert_ne!(rows_after(&history, RecordNumber(u64::MAX)), right);

    let before = files(directory.path());
    let copy = TempDir::new().unwrap();
    let kept = back_up(directory.path(), copy.path()).unwrap();
    assert_eq!((kept.last(), kept.time().unwrap()), (applied, Some(NOW)));
    assert_same(kept.rows(), &right);
    drop(kept);
    assert_eq!(files(directory.path()), before);
    let sizes = files(copy.path()).into_iter();
    let sizes: Vec<_> = sizes.map(|(name, bytes)| (name, bytes.len())).collect();
    assert!(
        sizes
            .iter()
            .all(|(name, size)| *size < before[name].len() || name != "journal")
    );
    // The machine goes on from a backup as from its own directory.
    let kept = Kept::open(copy.path()).unwrap();
    assert_same(kept.rows(), &right);
    drop(kept);
    let members = (1..=3).map(NodeId).collect();
    let node = Node::open(copy.path(), config(NodeId(2), &members)).unwrap();
    assert_eq!(node.waits_for(), None);
}

/// Whoever submitted it may have heard that it is saved: the leader needs only one of the others for
/// that, and which entries are committed gets to the disk later.
#[test]
fn a_backup_holds_what_its_machine_saved_last() {
    let mut machines = Machines::new(3);
    let applied = machines.node(2).applied();
    machines.submit(1, begin());
    let said = machines.said(1);
    machines.hand_and_save(2, 1, said);
    assert_eq!(machines.node(2).applied(), applied);
    let copy = TempDir::new().unwrap();
    let kept = back_up(machines.stop(2).path(), copy.path()).unwrap();
    assert!(kept.last() > applied);
}

#[test]
fn a_machine_that_runs_or_is_being_filled_is_not_backed_up() {
    let mut machines = Machines::new(3);
    let copy = TempDir::new().unwrap();
    let running = machines.nodes[&NodeId(2)].1.path().to_owned();
    assert!(matches!(back_up(&running, copy.path()), Err(Error::Log(_))));
    machines.lose_disk(3);
    let empty = machines.stop(3);
    let refused = back_up(empty.path(), copy.path());
    assert!(matches!(refused, Err(Error::NotWhole)));
    assert_eq!(files(copy.path()), BTreeMap::new());
}
