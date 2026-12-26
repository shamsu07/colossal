//! What a machine doesn't take, so that its memory and its messages stay within bounds.

use colossal_core::testing::scripts::to;
use colossal_core::{Command, Refusal};

use super::{HOME, Machines};
use crate::action::{Action, Answer};
use crate::ids::NodeId;

const MIB: usize = 1 << 20;

/// There is no such boundary, so all that comes of it is an entry of the log.
fn large(bytes: usize) -> Command {
    to(HOME, 1, vec![0; bytes])
}

#[test]
fn what_would_fit_no_message_never_gets_into_the_log() {
    let mut machines = Machines::new(1);
    let refusal = Answer::Refused(Refusal::NoBoundary);
    assert_eq!(machines.ask(1, large(MIB)), refusal);
    let applied = machines.node(1).applied();
    let refusal = Answer::Refused(Refusal::TooLarge);
    assert_eq!(machines.ask(1, large(32 * MIB)), refusal);
    assert_eq!(machines.node(1).applied(), applied);
}

#[test]
fn a_machine_whose_disk_is_stuck_takes_only_so_much_and_the_rest_later() {
    let mut machines = Machines::new(3);
    let (mut stuck, directory) = machines.nodes.remove(&NodeId(2)).unwrap();
    for _ in 0..48 {
        machines.submit(1, large(MIB));
        for _ in 0..3 {
            machines.node(1).tick();
            while let Some(told) = machines.go_on() {
                for (from, to, message) in told {
                    match machines.nodes.get_mut(&to) {
                        Some((node, _)) => node.receive(from, message),
                        None => stuck.receive(from, message),
                    }
                }
            }
            for action in stuck.take_actions().unwrap() {
                if let Action::Tell(to, message) = action {
                    machines.node(to.0).receive(NodeId(2), message);
                }
            }
        }
    }
    let taken = stuck.log.replica.log_bytes();
    assert!((30 * MIB..40 * MIB).contains(&taken), "{taken} bytes");

    machines.nodes.insert(NodeId(2), (stuck, directory));
    for _ in 0..200 {
        machines.node(1).tick();
        machines.settle();
    }
    let applied = machines.node(1).applied();
    assert_eq!(machines.node(2).applied(), applied);
}
