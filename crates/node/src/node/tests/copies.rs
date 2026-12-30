//! How a machine that lacks what the log no longer has takes in a copy of the state.

use colossal_core::{AgentChange, Command, RecordNumber};
use raft::eraftpb::{self, ConfState, MessageType, SnapshotMetadata};

use super::{Machines, NOW, agent};
use crate::action::{Action, Answer, Errand};
use crate::claimed::Claimed;
use crate::ids::NodeId;
use crate::message::{Message, Word};
use crate::state::CHECKPOINT;
use crate::work::NEVER_LEFT;

/// Machines of which the second misses so much that it needs a copy. It has all of that and gets
/// Raft's snapshot next, which is returned.
pub(super) fn before_the_snapshot() -> (Machines, Message) {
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
            if matches!(&message.word, Word::Raft(it) if it.msg_type() == MessageType::MsgSnapshot)
            {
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
    let piece = machines.message(1, piece);
    let node = machines.node(2);
    node.receive(NodeId(1), snapshot);
    node.receive(NodeId(1), piece);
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

/// A machine turned down entries before its copy came, and the leader hears of that afterwards. It
/// then sends the copy again, of which the machine has no use.
#[test]
fn a_copy_that_a_machine_has_already_keeps_nothing_from_it() {
    let (mut machines, snapshot) = before_the_snapshot();
    let Word::Raft(raft) = &snapshot.word else {
        panic!("not a snapshot");
    };
    let mut refusal = eraftpb::Message::default();
    refusal.set_msg_type(MessageType::MsgAppendResponse);
    (refusal.from, refusal.to, refusal.term) = (2, 1, raft.term);
    refusal.index = raft.get_snapshot().get_metadata().index;
    (refusal.reject, refusal.reject_hint) = (true, 1);
    machines.node(2).receive(NodeId(1), snapshot);
    while let Some(told) = machines.go_on() {
        for (from, to, message) in told {
            let is_arrival = matches!(&message.word, Word::Raft(it)
                if it.msg_type() == MessageType::MsgAppendResponse && it.index == refusal.index);
            machines.node(to.0).receive(from, message);
            if is_arrival && from == NodeId(2) {
                // Now it no longer counts as on its way.
                machines.node(1).tick();
                let late = Word::Raft(Box::new(refusal.clone()));
                let late = machines.message(2, late);
                machines.node(1).receive(from, late);
            }
        }
    }
    machines.ask(1, agent(1_000));
    for _ in 0..200 {
        machines.node(1).tick();
        machines.settle();
    }
    check_that_all_agree(machines);
}

#[test]
fn a_copy_tells_a_machine_that_its_call_is_stopped() {
    let mut machines = Machines::new(1);
    let Errand {
        attempt, gateway, ..
    } = machines.begin();
    let [mut knows_the_claim, mut knows_nothing] = [(); 2].map(|()| {
        let mut claimed = Claimed::new(NodeId(1));
        claimed.started(gateway.unwrap());
        claimed
    });
    let rows = machines.node(1).rows();
    let actions = knows_the_claim.skipped(rows, NOW).unwrap();
    assert!(matches!(actions[..], [Action::Call(_)]), "{actions:?}");

    let (agent, change) = (attempt.call.agent, AgentChange::End);
    machines.ask(1, Command::Agent { agent, change });
    let rows = machines.node(1).rows();
    let actions = knows_the_claim.skipped(rows, NOW).unwrap();
    assert!(matches!(actions[..], [Action::Stop(it)] if it == attempt));
    let actions = knows_nothing.skipped(rows, NOW).unwrap();
    assert!(actions.is_empty(), "{actions:?}");
    assert_eq!(knows_nothing.take_untold(), [(attempt, NEVER_LEFT)]);
}
