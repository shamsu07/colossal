//! What goes wrong with machines, their workers, gateways and doors, at random.

use std::time::{Duration, Instant};
use std::{env, fmt};

use super::machines::{Child, Machines};
use super::people::People;

/// A variable for a run that is longer or other than usual.
pub(crate) fn setting(name: &str, usual: u64) -> u64 {
    env::var(name).map_or(usual, |value| value.parse().unwrap())
}

pub(crate) struct Faults {
    end: Instant,
    next: Instant,
    /// When a machine that is dead or frozen comes back.
    repairs: [Option<Instant>; 3],
    machines: u64,
    workers: u64,
    gateways: u64,
    doors: u64,
}

impl fmt::Display for Faults {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            machines,
            workers,
            gateways,
            doors,
            ..
        } = self;
        write!(
            formatter,
            "{machines} faults of machines, {workers} workers, {gateways} gateways and {doors} doors killed"
        )
    }
}

impl Faults {
    /// For so long, on three machines.
    pub(crate) fn new(time: Duration) -> Self {
        let now = Instant::now();
        Self {
            end: now + time,
            next: now + Duration::from_secs(1),
            repairs: [None; 3],
            machines: 0,
            workers: 0,
            gateways: 0,
            doors: 0,
        }
    }

    /// Does what is due. In the end it repairs everything and says no.
    pub(crate) fn go_on(&mut self, machines: &mut Machines, people: &mut People) -> bool {
        let now = Instant::now();
        let is_over = now >= self.end;
        if now >= self.next && !is_over {
            self.next = now + people.time_between(500, 4_000);
            self.harm(machines, people, now);
        }
        for (id, repair) in (1..).zip(&mut self.repairs) {
            if repair.take_if(|at| is_over || now >= *at).is_some() {
                machines.repair(id);
                people.has_happened();
            }
        }
        !is_over
    }

    fn harm(&mut self, machines: &mut Machines, people: &mut People, now: Instant) {
        // At most one worker at a time, since a step that loses two is taken for the culprit.
        if let Some(id) = people.choose(&machines.awake())
            && machines.kill_child(id, Child::Worker)
        {
            self.workers += 1;
        }
        if let Some(id) = people.choose(&machines.awake())
            && machines.kill_child(id, Child::Gateway)
        {
            self.gateways += 1;
        }
        if let Some(id) = people.choose(&machines.awake())
            && machines.kill_child(id, Child::Door)
        {
            self.doors += 1;
        }
        let Some(id) = people.choose(&machines.awake()) else {
            return;
        };
        self.machines += 1;
        if people.choose(&[0, 0, 1]) == Some(1) {
            machines.freeze(id, true);
        } else {
            machines.kill(id);
        }
        people.has_happened();
        self.repairs[usize::from(id) - 1] = Some(now + people.time_between(10, 5_000));
    }
}
