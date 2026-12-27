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
fn a_leader_knows_how_all_machines_are_and_the_others_only_themselves() {
    let mut machines = Machines::new(3);
    let [fit, sick, full] = [Fitness::Fit, Fitness::Sick, Fitness::Full].map(Some);
    let known = |machines: &mut Machines, id| {
        let node = machines.node(id);
        [1, 2, 3].map(|other| node.fitness(NodeId(other)))
    };
    machines.node(2).set_fitness(Fitness::Sick);
    machines.node(3).set_fitness(Fitness::Full);
    machines.pass(30);
    assert_eq!(known(&mut machines, 1), [fit, sick, full]);
    assert_eq!(known(&mut machines, 2), [None, sick, None]);
    machines.node(2).set_fitness(Fitness::Fit);
    machines.pass(60);
    assert_eq!(known(&mut machines, 1), [fit, fit, full]);

    // A new leader hasn't heard from the others yet, and says so.
    machines.hand_over(2);
    assert_eq!(known(&mut machines, 2), [None, fit, None]);
    machines.pass(30);
    assert_eq!(known(&mut machines, 2), [fit, fit, full]);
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

#[test]
fn nothing_new_begins_while_the_disks_have_no_room() {
    for (count, full) in [(1, [1].as_slice()), (3, &[2, 3])] {
        let mut machines = Machines::new(count);
        let agent = machines.begin_claim().call.agent;
        assert!(matches!(machines.ask(1, super::agent(2)), Answer::Done(_)));
        for id in full {
            machines.node(*id).set_fitness(Fitness::Full);
        }
        machines.pass(15);
        assert!(machines.node(1).take_job().unwrap().is_none());
        assert_eq!(machines.ask(1, super::agent(3)), Answer::Full);
        let change = AgentChange::End;
        let end = machines.ask(1, Command::Agent { agent, change });
        assert!(matches!(end, Answer::Done(_)), "that makes room");

        // Without one machine the others are still a majority.
        machines.node(1).set_fitness(Fitness::Fit);
        if count == 3 {
            machines.node(3).set_fitness(Fitness::Fit);
        }
        machines.pass(40);
        assert!(machines.node(1).take_job().unwrap().is_some());
        assert!(matches!(machines.ask(1, super::agent(3)), Answer::Done(_)));
    }
}
