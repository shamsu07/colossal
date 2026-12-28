//! What a machine that stopped tells of all that happened before.

use colossal_core::testing::{State, assert_same};
use colossal_core::{Entry, RecordNumber, apply};
use tempfile::TempDir;

use super::copies::before_the_snapshot;
use super::{HOME, Machines, make};
use crate::action::Answer;
use crate::go_through;
use crate::ids::NodeId;

/// Goes through all of a machine's records. Each has to find the state that those before it left.
/// Returns them, and the first that is missing.
fn past_of(directory: &TempDir, scratch: &TempDir) -> (Vec<Entry>, Option<RecordNumber>) {
    let (mut rows, mut past) = (State::new(), Vec::new());
    let missing = go_through(directory.path(), scratch.path(), |found, entry| {
        assert_same(found, &rows);
        // Some are refused.
        let _ = apply(&mut rows, entry.clone());
        past.push(entry.clone());
        Ok(())
    });
    (past, missing.unwrap())
}

#[test]
fn each_record_is_shown_with_the_state_that_it_found() {
    let (mut machines, snapshot) = before_the_snapshot();
    machines.node(2).receive(NodeId(1), snapshot);
    machines.settle();
    let history = machines.node(1).take_history();

    let (past, missing) = past_of(&machines.stop(1), &TempDir::new().unwrap());
    assert_eq!((past.len(), missing), (history.len(), None));
    assert_eq!(past, history);

    // The log of this one starts after the copy that it got.
    let (past, missing) = past_of(&machines.stop(2), &TempDir::new().unwrap());
    assert_eq!((past.len(), missing), (0, Some(RecordNumber(1))));
}

#[test]
fn a_state_that_is_too_large_for_the_memory_is_written_down() {
    const LARGE: usize = 1 << 20;
    let mut machines = Machines::new(1);
    machines.begin();
    let text = "x".repeat(LARGE);
    for id in 2..42 {
        let answer = machines.ask(1, make(id, HOME, &text));
        assert!(matches!(answer, Answer::Done(_)), "{answer:?}");
    }
    let scratch = TempDir::new().unwrap();
    let (past, _) = past_of(&machines.stop(1), &scratch);
    assert!(past.len() >= 40);
    let written = scratch.path().join("state.redb").metadata().unwrap().len();
    assert!(written > 32 * LARGE as u64, "{written}");
}
