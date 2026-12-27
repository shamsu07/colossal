//! Who leads when a machine can't do a leader's work.

use std::fs;

use super::*;
use crate::state::CHECKPOINT_IF_FULL;

impl Machines {
    /// Lets so much time pass for all machines that are there.
    fn pass(&mut self, ticks: u64) {
        for _ in 0..ticks {
            for (node, _) in self.nodes.values_mut() {
                node.tick();
            }
            self.settle();
        }
    }

    /// Goes on with a machine that is alone, up to a checkpoint that isn't done yet.
    fn next_checkpoint(&mut self) -> Chore {
        let node = self.node(1);
        for _ in 0..100 {
            let mut chores = Vec::from_iter(node.take_batch().unwrap());
            for action in node.take_actions().unwrap() {
                if let Action::Do(chore) = action {
                    chores.push(chore);
                }
            }
            let place = chores.iter().position(|it| it.0.name() == "Checkpoint");
            let checkpoint = place.map(|place| chores.remove(place));
            for chore in chores {
                node.did(chore.run());
            }
            if let Some(checkpoint) = checkpoint {
                return checkpoint;
            }
        }
        panic!("no checkpoint");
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

/// What was deleted leaves room only once a checkpoint has it.
#[test]
fn a_full_machine_takes_a_checkpoint_soon() {
    let mut machines = Machines::new(2);
    machines.ask(1, super::agent(3));
    let mut go_on = |ticks, fitness| {
        machines.node(2).set_fitness(fitness);
        machines.pass(ticks);
        let node = machines.node(2);
        node.applied() == node.state.store.saved()
    };
    assert!(!go_on(CHECKPOINT_IF_FULL, Fitness::Fit));
    assert!(go_on(1, Fitness::Full));
}

#[test]
fn the_oldest_history_goes_when_its_room_is_needed() {
    let mut machines = Machines::new(1);
    machines.ask(1, super::agent(3));
    let archive = machines.nodes[&NodeId(1)]
        .1
        .path()
        .join("journal.archive/0");
    let [old, new] = [1, 1_000].map(|first| archive.join(format!("{first:020}")));
    fs::write(&new, []).unwrap();
    machines.node(1).shrink_history(0);
    machines.settle();
    assert!(old.exists());

    // It waits for the checkpoint that writes to it.
    machines.submit(1, super::agent(4));
    let checkpoint = machines.next_checkpoint();
    machines.node(1).shrink_history(1);
    machines.settle();
    assert!(old.exists());
    machines.node(1).did(checkpoint.run());
    machines.settle();
    assert_eq!((old.exists(), new.exists()), (false, true));
    machines.ask(1, super::agent(5));
    let node = machines.node(1);
    assert_eq!(node.state.store.saved(), node.applied());
}

#[test]
fn a_machine_may_end_once_another_leads_and_the_log_has_its_calls() {
    for count in [1, 3] {
        let mut machines = Machines::new(count);
        let attempt = machines.begin().attempt;
        assert!(matches!(machines.ask(1, super::agent(2)), Answer::Done(_)));
        machines.node(1).set_fitness(Fitness::Leaving);
        assert!(machines.node(1).take_job().unwrap().is_none());
        assert_eq!(machines.ask(1, super::agent(3)), Answer::AskAgain);
        machines.pass(60);
        assert_eq!(machines.leader() == 1, count == 1);
        assert!(!machines.node(1).may_end(), "its call is out");
        machines.node(1).settled(attempt, ANSWERED);
        assert!(!machines.node(1).may_end(), "the log doesn't have it");
        machines.pass(20);
        assert!(machines.node(1).may_end());
    }
}

#[test]
fn a_machine_that_is_alone_ends_only_once_its_records_are_saved() {
    let mut machines = Machines::new(1);
    assert!(machines.node(1).may_end());
    machines.submit(1, super::agent(3));
    assert!(!machines.node(1).may_end());
    machines.settle();
    assert!(machines.node(1).may_end());
}

#[test]
fn a_leader_that_others_need_may_not_end() {
    let mut machines = Machines::new(3);
    machines.pass(20);
    assert!(!machines.node(1).may_end());
    assert!(machines.node(2).may_end());
}
