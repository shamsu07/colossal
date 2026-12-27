//! What people hear of the machines.

use serde_json::{Value, json};

use super::town::Town;
use crate::Test;
use crate::client::{Client, wait_until};
use crate::machines::{Child, Machines};

pub(crate) const TESTS: &[Test] = tests![whoever_asks_the_leader_hears_which_machine_is_sick];

fn whoever_asks_the_leader_hears_which_machine_is_sick() {
    let town = Town::on(Machines::start(3));
    // One that leads, so that the lead moves too.
    let id = leader(&town);
    let sick = usize::from(id) - 1;
    town.machines.forbid_workers(id);
    town.machines.kill_child(id, Child::Worker);
    let mut right = [json!("well"), json!("well"), json!("well")];
    right[sick] = json!("workers_fail");
    wait_until(|| {
        let next = leader(&town);
        next != id && healths(&town, next) == right
    });
    // The sick one knows itself, and nothing of the others.
    let mut own = [Value::Null, Value::Null, Value::Null];
    own[sick] = json!("workers_fail");
    assert_eq!(healths(&town, id), own);
}

/// What the machine with this id says of all machines. Nothing while the lead moves, since nobody can
/// say then who may know.
fn machines(town: &Town, id: u16) -> Vec<Value> {
    let mut client = Client::new(town.machines.door(id), &town.key);
    let reply = client.get("/v1/cluster");
    if reply.status == 503 {
        return Vec::new();
    }
    reply.expect(200)["machines"].as_array().unwrap().clone()
}

fn healths(town: &Town, id: u16) -> Vec<Value> {
    let machines = machines(town, id).into_iter();
    machines.map(|machine| machine["health"].clone()).collect()
}

/// The machine that says of itself that it leads.
fn leader(town: &Town) -> u16 {
    let mut leader = None;
    wait_until(|| {
        let leads = |machine: &Value| machine["here"] == true && machine["role"] == "leads";
        leader = (1..=3).find(|id| machines(town, *id).iter().any(leads));
        leader.is_some()
    });
    leader.unwrap()
}
