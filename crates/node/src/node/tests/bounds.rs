//! What a machine doesn't take, so that its memory and its messages stay within bounds.

use std::iter;

use colossal_core::testing::scripts::{groundwork_in, to};
use colossal_core::{BoundaryChange, Command, Limits, Refusal, Time};

use super::{HOME, Machines, NOW, ROOM, agent, noise};
use crate::action::{Action, Answer};
use crate::ids::NodeId;

const MIB: usize = 1 << 20;

/// Nobody has a key yet, so all that comes of it is an entry of the log.
fn large(bytes: usize) -> Command {
    to(HOME, 1, noise(bytes))
}

#[test]
fn what_would_fit_no_message_never_gets_into_the_log() {
    let mut machines = Machines::new(1);
    let refusal = Answer::Refused(Refusal::NoPerson);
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

/// Whoever drives the node asks for actions until there are none, and hears nothing new meanwhile.
#[test]
fn a_leader_looks_for_what_goes_on_a_part_in_each_round() {
    let mut machines = Machines::new(1);
    for command in groundwork_in(Limits::NONE, HOME, ROOM) {
        machines.ask(1, command);
    }
    for id in 0..250 {
        machines.ask(1, agent(id));
    }
    let change = |change| Command::Boundary { id: HOME, change };
    machines.ask(1, change(BoundaryChange::Pause));
    for _ in 0..3 {
        assert_eq!(machines.node(1).take_job().unwrap(), None);
    }
    machines.ask(1, change(BoundaryChange::Resume));

    let node = machines.node(1);
    let mut begun = Vec::new();
    while node.next_wake() == Some(Time(0)) {
        node.set_time(NOW);
        for _ in 0..3 {
            node.take_actions().unwrap();
        }
        let jobs = iter::from_fn(|| node.take_job().unwrap());
        begun.push(jobs.count());
    }
    assert_eq!(begun, [200, 50]);
}
