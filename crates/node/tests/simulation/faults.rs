//! What goes wrong, and when.

use colossal_core::Time;
use colossal_core::testing::Dice;
use colossal_node::{Fitness, Node};

use crate::cluster::{Cluster, PATIENCE};
use crate::machine::{End, Life, Machine};

const SECOND: u64 = 1_000;

/// Longer than any scene.
const LONG: u64 = 60 * SECOND;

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

    /// A machine loses its disk, and the leader doesn't hear of that. So it saves a record with the old
    /// promise and the third machine, after that one has said how far it is. The leader's own disk is
    /// too slow, and lacks the record after a crash.
    pub(crate) fn crash_between_two_questions(&mut self) {
        self.mend();
        let leader = self.wait_until_whole();
        let [forgetful, third] = self.others(leader);
        self.shared.is_calm = false;
        self.machines[leader].latency = LONG;
        self.cut(leader, third, LONG);
        self.wait_for(|it| it.compare_two(forgetful, third, Node::has_saved_more_than));
        self.pass(20);
        self.cut(leader, forgetful, LONG);
        self.lose_disk(forgetful, self.shared.now);
        self.pass(250);
        self.cut(forgetful, third, LONG);
        self.cut(leader, third, 0);
        let is_saved = self.wait_for(|it| {
            it.compare_two(third, leader, |third, leader| {
                third.applied() > leader.applied()
            })
        });
        self.stop(leader, End::PowerCut, self.shared.now);
        self.machines[leader].latency = 10;
        self.cut(leader, third, LONG);
        self.cut(leader, forgetful, 0);
        self.pass(5 * SECOND);
        if is_saved {
            self.shared.note("leaders crashed between two questions");
        }
    }

    /// Whether it came to that soon.
    fn wait_for(&mut self, mut is_so: impl FnMut(&mut Self) -> bool) -> bool {
        let until = self.shared.now + 5 * SECOND;
        while self.shared.now < until {
            self.step();
            if is_so(self) {
                return true;
            }
        }
        false
    }

    fn compare_two(&mut self, one: usize, other: usize, is_so: fn(&Node, &Node) -> bool) -> bool {
        let [one, other] = self.machines.get_disjoint_mut([one, other]).unwrap();
        let nodes = one.node().zip(other.node());
        nodes.is_some_and(|(one, other)| is_so(one, other))
    }

    /// Waits until all machines have everything and one leads. Returns its place.
    fn wait_until_whole(&mut self) -> usize {
        for _ in 0..PATIENCE {
            self.step();
            let are_whole = self.machines.iter().all(Machine::is_whole);
            if let Some(leader) = self.leader().filter(|_| are_whole) {
                return usize::from(leader.0) - 1;
            }
        }
        panic!("all is mended, so all are filled and one leads");
    }

    /// The other two, in any order.
    fn others(&mut self, machine: usize) -> [usize; 2] {
        let ways = self.shared.dice.pick(&[[1, 2], [2, 1]]);
        ways.map(|it| (machine + it) % 3)
    }

    /// Cuts both ways between two machines for so long.
    fn cut(&mut self, one: usize, other: usize, time: u64) {
        let until = self.shared.now + time;
        let [one, other] = [one, other].map(|it| self.machines[it].id);
        self.shared.network.cut(one, other, until);
        self.shared.network.cut(other, one, until);
    }

    fn pass(&mut self, time: u64) {
        let until = self.shared.now + time;
        while self.shared.now < until {
            self.step();
        }
    }

    /// A machine is being filled, and then the leader stops, or its disk dies as well. The other two
    /// go on alone, as long as nothing went with those disks.
    pub(crate) fn lose_the_leader_too(&mut self) {
        let leader = self.wait_until_whole();
        let [filled, other] = self.others(leader);
        self.lose_disk(filled, self.shared.now);
        // Sometimes the third lags behind, or the leader is gone at once.
        let ids = [leader, other].map(|it| self.machines[it].id);
        if self.shared.dice.roll(2) == 0 {
            let until = self.shared.now + self.shared.dice.roll(SECOND);
            self.shared.network.cut(ids[0], ids[1], until);
        }
        let mut wait = self.shared.dice.roll(30);
        while !self.compare_two(filled, other, Node::can_go_on_with) || wait > 0 {
            wait = wait.saturating_sub(1);
            self.step();
            if self.machines[filled].is_whole() {
                return;
            }
        }
        let until = self.shared.now + 60 * SECOND;
        if self.shared.dice.roll(2) == 0 {
            self.stop(leader, End::PowerCut, until);
            self.shared.note("leaders stopped while another was filled");
        } else {
            self.stop(leader, End::PowerCut, self.shared.now);
            self.machines[leader].lose_disk();
            self.shared
                .note("leaders' disks lost while another was filled");
        }
        while self.shared.now < until {
            self.step();
            if self.leader().is_some_and(|id| id != ids[0]) {
                return;
            }
        }
        panic!("two machines have all, and neither leads");
    }
}

fn any_length(dice: &mut Dice) -> u64 {
    let most = dice.pick(&[SECOND, 5 * SECOND, 20 * SECOND]);
    dice.roll(most)
}
