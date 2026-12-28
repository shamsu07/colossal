//! `colossal status` shows the machines of a cluster.

use colossal_door::view::{Cluster, Health, Machine, Role};

use crate::arguments::Arguments;
use crate::client::Client;
use crate::failure::Result;
use crate::screen::{Cell, Colour, Screen};

const PATH: &str = "/v1/cluster";

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let client = Client::open(arguments)?;
    // Only the one that leads knows how the others are.
    let leads = |machine: &Machine| machine.here && machine.role == Role::Leads;
    let mut all = client.get_from_all::<Cluster>(PATH).into_iter();
    let cluster = all.find(|cluster| cluster.machines.iter().any(leads));
    let cluster = cluster.map_or_else(|| client.get(PATH), Ok)?;
    screen.show(&cluster, |cluster| describe(cluster, screen));
    Ok(())
}

fn describe(cluster: &Cluster, screen: Screen) -> String {
    let rows: Vec<[Cell; 4]> = cluster.machines.iter().map(row).collect();
    let table = screen.table(["MACHINE", "ADDRESS", "ROLE", "HEALTH"], &rows);
    [table, String::new(), conclude(cluster)].join("\n")
}

fn row(machine: &Machine) -> [Cell; 4] {
    let role = match machine.role {
        Role::Leads => Cell::new("leads", Colour::Green),
        Role::Follows => "follows".into(),
        Role::Away => Cell::new("away", Colour::Red),
    };
    let health = match machine.health {
        None if machine.role == Role::Away => "".into(),
        None => "not known yet".into(),
        Some(Health::Well) => Cell::new("well", Colour::Green),
        Some(Health::WorkersFail) => Cell::new("workers fail", Colour::Red),
        Some(Health::DiskFull) => Cell::new("disk nearly full", Colour::Yellow),
        Some(Health::Leaving) => Cell::new("about to end", Colour::Yellow),
        Some(Health::Filling) => Cell::new("being filled", Colour::Yellow),
    };
    let address = machine.address.as_deref().unwrap_or("alone");
    [
        machine.machine.to_string().into(),
        address.into(),
        role,
        health,
    ]
}

/// What it comes to, with what to do.
fn conclude(cluster: &Cluster) -> String {
    let machines = &cluster.machines;
    let named = |is_so: &dyn Fn(&Machine) -> bool| {
        let such = machines.iter().filter(|machine| is_so(machine));
        let such: Vec<_> = such.map(|machine| machine.machine.to_string()).collect();
        (!such.is_empty()).then(|| such.join(" and "))
    };
    let away = machines.iter().filter(|it| it.role == Role::Away).count();
    let more = (machines.len().saturating_sub(1) / 2).saturating_sub(away);
    let mut lines = Vec::new();
    if let Some(names) = named(&|it| it.role == Role::Away) {
        let left = match more {
            0 => "The cluster goes on, but stops if one more is lost".to_owned(),
            more => format!("The cluster goes on, and still does if {more} more are lost"),
        };
        lines.push(format!(
            "Nobody hears of machine {names}. {left}. Start it again."
        ));
    }
    if let Some(names) = named(&|it| it.health == Some(Health::DiskFull)) {
        lines.push(format!("Make room on the disk of machine {names}."));
    }
    if let Some(names) = named(&|it| it.health == Some(Health::WorkersFail)) {
        lines.push(format!(
            "Agents can't run on machine {names}. `colossal doctor` finds out why, there."
        ));
    }
    if lines.is_empty() {
        lines.push(match machines.len() {
            1 => "All is well. If this machine is lost, the cluster is, too.".to_owned(),
            count => format!("All is well. The cluster goes on if {more} of the {count} is lost."),
        });
    }
    lines.join("\n")
}
