//! New machines that go on with what a backup of an old one holds.

use std::path::Path;

use colossal_core::testing::{State, assert_same};
use colossal_core::{BoundaryChange, CallState, Entry, Record};
use colossal_log::{Saved, Stopped};

use super::kept::{files, rows_after};
use super::*;
use crate::log::{GROUP, JOURNAL};
use crate::{back_up, restore};

const KEY: Digest = Digest([8; 32]);

/// Gives the machine `id` of so many what the copy holds.
fn restored(copy: &Path, id: u16, count: u16) -> Result<TempDir> {
    let members = (1..=count).map(NodeId).collect();
    let directory = TempDir::new().unwrap();
    let own = (NodeId(id), &members);
    restore(copy, directory.path(), own, ("first".into(), KEY))?;
    Ok(directory)
}

/// What a machine's log is at its first start.
fn log_of(directory: &TempDir) -> Saved {
    let journal = Stopped::open(&directory.path().join(JOURNAL)).unwrap();
    journal.read().unwrap().1.remove(&GROUP).unwrap()
}

/// The state of the only call.
fn call_in(rows: &State) -> CallState {
    let mut calls = rows.values().filter_map(|row| match row {
        Row::Call(call) => Some(call.state),
        _ => None,
    });
    calls.next().unwrap()
}

/// The first machine writes checkpoints whenever it can and the second never does, so the one has
/// everything in its state and the other in its log.
#[test]
fn a_cluster_that_is_gone_goes_on_from_the_backup_of_one_machine() {
    for (source, count) in [(1, 3), (2, 3), (2, 1), (2, 5)] {
        let mut old = Machines::new(3);
        old.begin();
        let history = old.node(source).take_history();
        let copy = TempDir::new().unwrap();
        let kept = back_up(old.stop(source).path(), copy.path()).unwrap();
        let (last, time) = (kept.last(), kept.time().unwrap().unwrap());
        let mut right = rows_after(&history, last);
        assert!(matches!(call_in(&right), CallState::Claimed { .. }));
        drop((kept, old));

        let new = |id| (NodeId(id), restored(copy.path(), id, count).unwrap());
        let directories: BTreeMap<_, _> = (1..=count).map(new).collect();
        let logs: Vec<_> = directories.values().map(log_of).collect();
        for log in &logs {
            assert_eq!(log.entries, logs[0].entries);
            assert_eq!(log.state, logs[0].state);
            assert_eq!(log.snapshot, logs[0].snapshot);
            // A machine that lags behind takes no copy with others.
            let members = log.snapshot.get_metadata().get_conf_state();
            assert_eq!(members.voters, (1..=count.into()).collect::<Vec<u64>>());
        }
        let mut machines = Machines::on(directories);
        // Else its requests would look like those of the old one.
        machines.askers = 1_000;
        let first = Entry {
            number: RecordNumber(last.0 + 1),
            time,
            record: Record::Restore {
                name: "first".into(),
                key: KEY,
            },
        };
        colossal_core::apply(&mut right, first).unwrap();
        for id in 1..=count {
            assert_same(machines.node(id).rows(), &right);
        }
        assert!(matches!(call_in(&right), CallState::Unknown { .. }));

        assert!(matches!(machines.ask(1, agent(2)), Answer::Done(_)));
        assert!(machines.node(1).take_job().unwrap().is_none());
        assert!(machines.wanted.is_empty(), "{:?}", machines.wanted);
        let resume = Command::Boundary {
            id: TOP,
            change: BoundaryChange::Resume,
        };
        assert!(matches!(machines.ask(1, resume), Answer::Done(_)));
        machines.node(1).set_time(NOW);
        machines.settle();
        assert!(machines.node(1).take_job().unwrap().is_some());
        assert!(machines.wanted.is_empty(), "{:?}", machines.wanted);
    }
}

#[test]
fn what_can_not_be_restored_leaves_nothing_behind() {
    let mut machines = Machines::new(3);
    for blank in [machines.stop(2), TempDir::new().unwrap()] {
        let refused = restored(blank.path(), 1, 3);
        assert!(matches!(refused, Err(Error::Blank)), "{refused:?}");
    }
    machines.lose_disk(3);
    let filling = machines.stop(3);
    let refused = restored(filling.path(), 1, 3);
    assert!(matches!(refused, Err(Error::NotWhole)), "{refused:?}");

    let mut machines = Machines::new(1);
    machines.begin();
    let whole = machines.stop(1);
    let taken = restored(whole.path(), 1, 1).unwrap();
    let before = files(taken.path());
    let members = [NodeId(1)].into();
    let own = (NodeId(1), &members);
    let refused = restore(whole.path(), taken.path(), own, ("first".into(), KEY));
    assert!(matches!(refused, Err(Error::Occupied)), "{refused:?}");
    assert_eq!(files(taken.path()), before);
}
