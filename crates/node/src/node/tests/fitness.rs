//! Who leads when a machine can't do a leader's work.

use super::*;

impl Machines {
    /// Lets so much time pass for all machines that are there.
    fn pass(&mut self, ticks: u32) {
        for _ in 0..ticks {
            for (node, _) in self.nodes.values_mut() {
                node.tick();
            }
            self.settle();
        }
    }

    fn leader(&mut self) -> u16 {
        self.node(1).leader().unwrap().0
    }
}

#[test]
fn a_sick_machine_leaves_the_lead_to_one_that_is_fit() {
    for (sick, fit) in [([1, 2], 3), ([1, 3], 2)] {
        let mut machines = Machines::new(3);
        for id in sick {
            machines.node(id).set_fitness(Fitness::Sick);
        }
        machines.pass(30);
        assert_eq!(machines.leader(), fit);
        machines.pass(200);
        assert_eq!(machines.leader(), fit, "it has no reason to go on");
        assert!(matches!(machines.ask(1, begin()), Answer::Done(_)));
    }
}

#[test]
fn a_leader_stays_while_nobody_else_is_fit() {
    let mut machines = Machines::new(3);
    for id in [2, 3, 1] {
        machines.node(id).set_fitness(Fitness::Sick);
        machines.pass(15);
    }
    // One that leads for the first time hears from the others before it tries to hand the lead on.
    for leader in [1, 2, 1] {
        if machines.leader() != leader {
            machines.hand_over(leader);
        }
        let term = machines.node(leader).lead.as_ref().unwrap().term;
        machines.pass(200);
        let lead = machines.node(leader).lead.as_ref();
        assert_eq!(lead.map(|lead| lead.term), Some(term));
    }
    // One that says nothing any more is fit again.
    machines.node(2).set_fitness(Fitness::Fit);
    machines.pass(60);
    assert_eq!(machines.leader(), 2);
}

#[test]
fn a_leader_that_is_sick_tries_one_machine_after_the_other() {
    for away in [2, 3] {
        let mut machines = Machines::new(3);
        let _gone = machines.nodes.remove(&NodeId(away));
        machines.node(1).set_fitness(Fitness::Sick);
        machines.pass(60);
        assert_eq!(machines.leader(), 5 - away);
    }
}
