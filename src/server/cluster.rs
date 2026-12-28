//! What people hear of the machines.

use std::time::Instant;

use colossal_door::view::{Cluster, Health, Machine, Role};
use colossal_node::{Fitness, Node, NodeId};

use super::links::Links;

/// All machines, as far as this one knows, which has this id.
pub(super) fn view(own: NodeId, node: &Node, links: Option<&Links>) -> Cluster {
    let leader = node.leader();
    let machine = |id, address, is_there| Machine {
        machine: u64::from(id),
        address,
        role: if Some(NodeId(id)) == leader {
            Role::Leads
        } else if is_there {
            Role::Follows
        } else {
            Role::Away
        },
        health: node.fitness(NodeId(id)).filter(|_| is_there).map(health),
        here: NodeId(id) == own,
    };
    let machines = match links {
        None => vec![machine(own.0, None, true)],
        Some(links) => {
            let machines = links.machines(Instant::now());
            let machines = machines.map(|(id, address, is_there)| {
                let is_there = is_there || id == own;
                machine(id.0, Some(address.to_string()), is_there)
            });
            machines.collect()
        }
    };
    Cluster { machines }
}

fn health(fitness: Fitness) -> Health {
    match fitness {
        Fitness::Fit => Health::Well,
        Fitness::Sick => Health::WorkersFail,
        Fitness::Full => Health::DiskFull,
        Fitness::Leaving => Health::Leaving,
        Fitness::Filling => Health::Filling,
    }
}
