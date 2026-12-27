//! What goes wrong, and when.

use colossal_core::Time;
use colossal_core::testing::Dice;
use colossal_node::Fitness;

use crate::cluster::Cluster;
use crate::machine::{End, Life};

const SECOND: u64 = 1_000;

impl Cluster {
    /// Sets how much goes wrong in this run.
    pub(crate) fn choose_faults(&mut self) {
        let dice = &mut self.shared.dice;
        self.shared.network.faults = dice.pick(&[0, 2, 10]);
        self.pace = dice.pick(&[300, 1_000, 4_000]);
    }

    /// Lets something go wrong now and then.
    pub(crate) fn harm(&mut self) {
        let claimant = self.shared.claimant.take();
        let dice = &mut self.shared.dice;
        if let Some(id) = claimant
            && dice.roll(10) == 0
        {
            // The others get the claim, and one of them will lead before it hears of that.
            let until = self.shared.now + 2 * SECOND + any_length(dice);
            for other in self.machines.iter().filter(|other| other.id != id) {
                self.shared.network.cut(other.id, id, until);
            }
        }
        if dice.roll(self.pace) >= 10 {
            return;
        }
        let machine = usize::try_from(dice.roll(3)).unwrap();
        let until = self.shared.now + any_length(dice);
        match dice.roll(14) {
            0 | 1 => self.stop(machine, End::Kill, until),
            2 | 3 => self.stop(machine, End::PowerCut, until),
            4 => {
                for machine in 0..3 {
                    self.stop(machine, End::PowerCut, until);
                }
            }
            5 | 6 => self.cut_off(machine, until),
            7 => self.machines[machine].kill_any_gateway(dice),
            8 => self.machines[machine].freeze_gateways(until, dice),
            9 => {
                let fitness =
                    dice.pick(&[Fitness::Fit, Fitness::Sick, Fitness::Full, Fitness::Leaving]);
                if fitness != Fitness::Fit && self.leader() == Some(self.machines[machine].id) {
                    self.shared.note("unfit leaders");
                }
                self.machines[machine].set_fitness(fitness);
            }
            10 => self.machines[machine].fail_after(dice.roll(50)),
            11 => self.machines[machine].latency = dice.pick(&[5, 10, 100, 1_500]),
            12 => self.lose_disk(machine, until),
            _ => self.machines[machine].ahead = dice.roll(5 * SECOND),
        }
    }

    fn stop(&mut self, machine: usize, end: End, until: u64) {
        if matches!(self.machines[machine].life, Life::Runs(_)) {
            self.machines[machine].stop(end, until, &mut self.shared);
        }
    }

    /// Nobody survives that two of three machines lose their disks at the same time. An empty disk may
    /// be there so soon that messages from before are still on their way.
    fn lose_disk(&mut self, machine: usize, until: u64) {
        let soon = self.shared.now + self.shared.dice.roll(100);
        let until = self.shared.dice.pick(&[soon, until]);
        let mut others = (0..3).filter(|other| *other != machine);
        if others.all(|other| self.machines[other].is_whole()) {
            self.stop(machine, End::PowerCut, until);
            self.machines[machine].lose_disk();
            self.shared.note("lost disks");
        }
    }

    /// Cuts some or all ways between this machine and the others.
    fn cut_off(&mut self, machine: usize, until: u64) {
        let id = self.machines[machine].id;
        let others = self.machines.iter().map(|other| other.id);
        for other in others.filter(|other| *other != id) {
            let ways = self.shared.dice.roll(4);
            if ways != 0 {
                self.shared.network.cut(id, other, until);
            }
            if ways != 1 {
                self.shared.network.cut(other, id, until);
            }
        }
    }

    /// From now on nothing goes wrong, and what did is mended.
    pub(crate) fn mend(&mut self) {
        self.shared.is_calm = true;
        self.shared.network.heal();
        self.shared.people.raise_limits(Time(self.shared.now));
        for machine in &mut self.machines {
            machine.thaw_gateways();
            machine.latency = 10;
            machine.stop_failing(&mut self.shared);
            if let Life::Down(until) = &mut machine.life {
                *until = 0;
            }
        }
        // One of the others may stay as it is.
        self.machines[0].set_fitness(Fitness::Fit);
        self.machines[1].set_fitness(Fitness::Fit);
    }
}

fn any_length(dice: &mut Dice) -> u64 {
    let most = dice.pick(&[SECOND, 5 * SECOND, 20 * SECOND]);
    dice.roll(most)
}
