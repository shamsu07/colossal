//! How a machine that lacks what the log no longer has takes in a copy of the state.

use colossal_core::RecordNumber;
use raft::eraftpb::{self, ConfState, MessageType, SnapshotMetadata};

use super::{Machines, agent};
use crate::action::Answer;
use crate::ids::NodeId;
use crate::message::{Message, Word};
use crate::state::CHECKPOINT;

/// Machines of which the second misses so much that it needs a copy. It has all of that and gets
/// Raft's snapshot next, which is returned.
fn before_the_snapshot() -> (Machines, Message) {
    let mut machines = Machines::new(3);
    machines.ask(1, agent(0));
    let away = machines.nodes.remove(&NodeId(2)).unwrap();
    for id in 1..100 {
        machines.ask(1, agent(id));
    }
    machines.nodes.insert(NodeId(2), away);
    for _ in 0..1_000 {
        machines.node(1).tick();
        for (from, to, message) in machines.go_on().unwrap_or_default() {
            if matches!(&message.0, Word::Raft(it) if it.msg_type() == MessageType::MsgSnapshot) {
                return (machines, message);
            }
            machines.node(to.0).receive(from, message);
        }
    }
    panic!("nobody needs a copy");
}

/// The second machine goes on from the copy.
fn check_that_all_agree(mut machines: Machines) {
    machines.settle();
    let applied = machines.node(1).applied();
    assert_eq!(machines.node(2).applied(), applied);
}

#[test]
fn a_snapshot_whose_state_is_not_here_is_not_taken() {
    let mut machines = Machines::new(3);
    let conf_state = Some(ConfState::from((vec![1, 2, 3], Vec::new())));
    let mut message = eraftpb::Message::default();
    message.set_msg_type(MessageType::MsgSnapshot);
    (message.from, message.to) = (1, 2);
    message.term = machines.node(1).log.replica.term();
    message.mut_snapshot().metadata = Some(SnapshotMetadata {
        conf_state,
        index: 1_000,
        term: message.term,
    });
    machines.hear(1, 2, Word::Raft(Box::new(message)));
    assert!(matches!(machines.ask(2, agent(1)), Answer::Refused(_)));
}

#[test]
fn no_piece_takes_the_place_of_a_copy_that_the_log_will_start_after() {
    let (mut machines, snapshot) = before_the_snapshot();
    let piece = Word::Piece {
        record: RecordNumber(1_000),
        place: 0,
        bytes: vec![1],
    };
    let node = machines.node(2);
    node.receive(NodeId(1), snapshot);
    node.receive(NodeId(1), Message(piece));
    check_that_all_agree(machines);
}

#[test]
fn a_checkpoint_waits_for_the_copy_that_the_log_starts_after() {
    let (mut machines, snapshot) = before_the_snapshot();
    let node = machines.node(2);
    assert!(node.applied() > node.state.store.saved());
    node.receive(NodeId(1), snapshot);
    for _ in 0..CHECKPOINT {
        node.tick();
    }
    check_that_all_agree(machines);
}
