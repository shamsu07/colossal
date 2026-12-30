//! `colossal status` shows the machines of a cluster.

use colossal_door::view::{Cluster, Health, Machine, Role};

use crate::arguments::Arguments;
use crate::client::{Address, Client};
use crate::failure::Result;
use crate::paused::{self, Seen};
use crate::screen::{Cell, Colour, Screen, Text};

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let client = Client::open(arguments)?;
    let address = Address::new(["cluster"]);
    // Only the one that leads knows how the others are.
    let leads = |machine: &Machine| machine.here && machine.role == Role::Leads;
    let mut all = client.get_from_all::<Cluster>(&address).into_iter();
    let led = all.find(|cluster| cluster.machines.iter().any(leads));
    // Without one that leads nobody can say what is paused, and how the machines are matters more.
    let paused = led.as_ref().and_then(|_| paused::find(&client, None).ok()?);
    let it = led.map_or_else(|| client.get(&address), Ok)?;
    screen.show(&Seen { it, paused }, |seen| describe(arguments, seen));
    Ok(())
}

fn describe(arguments: &Arguments, Seen { it, paused }: &Seen<Cluster>) -> Text {
    let rows: Vec<[Cell; 4]> = it.machines.iter().map(row).collect();
    let table = Screen::table(["MACHINE", "ADDRESS", "ROLE", "HEALTH"], &rows);
    let mut words = conclude(it, paused.is_some());
    if let Some(paused) = paused {
        words = format!("{words}\n\n{}", paused::describe(arguments, paused));
    }
    table + "\n\n" + words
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
fn conclude(cluster: &Cluster, is_paused: bool) -> String {
    let machines = &cluster.machines;
    let named = |is_so: &dyn Fn(&Machine) -> bool| {
        let such = machines.iter().filter(|machine| is_so(machine));
        let such: Vec<_> = such.map(|machine| machine.machine.to_string()).collect();
        (!such.is_empty()).then(|| such.join(" and "))
    };
    let is_unknown = |it: &Machine| it.role != Role::Away && it.health.is_none();
    let missing = machines.iter().filter(|it| !counts(it)).count();
    let more = (machines.len().saturating_sub(1) / 2).checked_sub(missing);
    let left = match more {
        None => "The cluster needs more than half of its machines to go on".to_owned(),
        Some(0) => "The cluster goes on, but stops if one more is lost".to_owned(),
        Some(more) => format!("The cluster goes on, and still does if {more} more are lost"),
    };
    let mut lines = Vec::new();
    if let Some(names) = named(&|it| it.health == Some(Health::Filling)) {
        lines.push(format!(
            "Machine {names} gets everything from the others. {left}. Wait until that is done \
             before you stop another one."
        ));
    }
    if let Some(names) = named(&|it| it.role == Role::Away) {
        lines.push(format!(
            "Nobody hears of machine {names}. {left}. Start it again."
        ));
    }
    if let Some(names) = named(&|it| it.health == Some(Health::Leaving)) {
        lines.push(format!(
            "Machine {names} is about to end. {left}. Start it again before you stop another one."
        ));
    }
    if let Some(names) = named(&is_unknown) {
        lines.push(format!(
            "Nobody has heard yet how machine {names} is. {left}. Ask again in a moment."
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
        let who = if is_paused { "Each machine" } else { "All" };
        lines.push(match machines.len() {
            1 => format!("{who} is well. If this machine is lost, the cluster is, too."),
            count => {
                let more = more.unwrap_or(0);
                format!("{who} is well. The cluster goes on if {more} of the {count} is lost.")
            }
        });
    }
    lines.join("\n")
}

/// Whether it is known to have everything and to go on, so that others may be lost.
fn counts(machine: &Machine) -> bool {
    machine.role != Role::Away
        && match machine.health {
            Some(Health::Well | Health::WorkersFail | Health::DiskFull) => true,
            Some(Health::Leaving | Health::Filling) | None => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What it comes to if the last ones of so many machines are like this, and the others well.
    fn conclusion(count: u64, last: &[Option<Health>]) -> String {
        let well = count - u64::try_from(last.len()).unwrap();
        let healths = (0..well).map(|_| Some(Health::Well)).chain(last.to_vec());
        let machines = (1..).zip(healths).map(|(machine, health)| Machine {
            machine,
            address: None,
            role: Role::Follows,
            health,
            here: false,
        });
        let machines = machines.collect();
        conclude(&Cluster { machines }, false)
    }

    #[test]
    fn only_a_machine_that_is_known_to_be_whole_makes_up_for_one_that_is_lost() {
        assert!(conclusion(3, &[]).contains("goes on if 1 of the 3 is lost"));
        for (health, start) in [
            (Some(Health::Filling), "Machine 3 gets everything"),
            (Some(Health::Leaving), "Machine 3 is about to end"),
            (None, "Nobody has heard yet how machine 3 is"),
        ] {
            let one = conclusion(3, &[health]);
            assert!(one.starts_with(start), "{one}");
            assert!(one.contains("stops if one more is lost"), "{one}");
            assert!(!one.contains("All is well"), "{one}");
            let two = conclusion(3, &[health; 2]);
            assert!(!two.contains("The cluster goes on"), "{two}");
            assert!(conclusion(5, &[health]).contains("still does if 1 more are lost"));
        }
    }
}
