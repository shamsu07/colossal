//! Machines that can't do a leader's work, though they run.

use super::Test;
use super::agents::{COUNTS, PROGRAM, Told, heard, put_program, tell};
use super::machines::{Child, Machines};
use super::people::People;

pub(crate) const TESTS: &[Test] = tests![a_machine_whose_workers_fail_leaves_the_lead_to_another];

fn a_machine_whose_workers_fail_leaves_the_lead_to_another() {
    let mut machines = Machines::start(3);
    let mut people = People::new(&mut machines, 1);
    put_program(&mut machines, &mut people, PROGRAM, COUNTS);
    let mut told = Told::new();
    // One of the two didn't lead before.
    for fit in [1, 2] {
        let others: Vec<_> = machines.all().filter(|id| *id != fit).collect();
        for id in &others {
            machines.forbid_workers(*id);
            while machines.kill_child(*id, Child::Worker) {}
        }
        for agent in 0..10 {
            tell(&mut machines, &mut people, &mut told, agent);
        }
        people.wait(&mut machines);
        heard(&mut machines, &people, &told);
        for id in others {
            machines.allow_workers(id);
        }
    }
}
