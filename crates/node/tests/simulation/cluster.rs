//! The course of a run: faults for a while, and then calm until nothing is left to do.

use std::collections::{BTreeMap, BTreeSet};

use colossal_core::testing::{Dice, Provider, State};
use colossal_core::{RecordNumber, Time, apply, next_wake};
use colossal_node::{Fitness, NodeId};
use colossal_store::decode_record;

use crate::agents::{CALM, START};
use crate::machine::{Life, Machine};
use crate::network::Network;
use crate::people::People;
use crate::truth::Truth;

/// How long things go wrong, in simulated milliseconds.
const HARM: u64 = 40_000;

/// How much time passes in one step, in milliseconds.
const STEP: u64 = 10;

/// So many steps in the calm have to be enough.
pub(crate) const PATIENCE: u64 = 200_000;

pub(crate) struct Cluster {
    pub(crate) machines: Vec<Machine>,
    pub(crate) shared: Shared,
    /// In a step, something goes wrong with ten chances in so many.
    pub(crate) pace: u64,
}

/// What is outside of all machines.
pub(crate) struct Shared {
    pub(crate) now: u64,
    pub(crate) dice: Dice,
    pub(crate) network: Network,
    pub(crate) provider: Provider,
    pub(crate) people: People,
    pub(crate) truth: Truth,
    /// The machine that just had a `once` call claimed.
    pub(crate) claimant: Option<NodeId>,
    pub(crate) has_begun: bool,
    pub(crate) is_calm: bool,
    /// How often each thing happened that a run is there to survive.
    pub(crate) seen: BTreeMap<&'static str, u64>,
}

impl Shared {
    pub(crate) fn note(&mut self, what: &'static str) {
        *self.seen.entry(what).or_default() += 1;
    }
}

impl Cluster {
    pub(crate) fn new(seed: u64) -> Self {
        let mut dice = Dice(seed);
        let ids: BTreeSet<_> = [1, 2, 3].map(NodeId).into();
        let machines = ids.iter().map(|id| Machine::new(*id, &ids, &mut dice));
        let machines = machines.collect();
        let mut people = People::default();
        people.begin(&mut dice);
        let mut cluster = Self {
            machines,
            shared: Shared {
                now: START,
                dice,
                network: Network::default(),
                provider: Provider::default(),
                people,
                truth: Truth::default(),
                claimant: None,
                has_begun: false,
                is_calm: false,
                seen: BTreeMap::new(),
            },
            pace: 0,
        };
        for _ in 0..PATIENCE {
            if cluster.shared.people.have_begun() {
                break;
            }
            cluster.step();
        }
        assert!(cluster.shared.people.have_begun(), "nothing begins");
        cluster.shared.has_begun = true;
        cluster.choose_faults();
        cluster
    }

    /// Returns how often what happened.
    pub(crate) fn run(mut self) -> BTreeMap<&'static str, u64> {
        let end = self.shared.now + HARM;
        while self.shared.now < end {
            self.step();
            self.harm();
        }
        self.crash_between_two_questions();
        self.mend();
        self.lose_the_leader_too();
        self.end();
        self.check_leader();
        self.check_end();
        self.shared.truth.count(&mut self.shared.seen);
        self.shared.seen
    }

    pub(crate) fn step(&mut self) {
        let Self {
            machines, shared, ..
        } = self;
        shared.now += STEP;
        while let Some((from, to, message)) = shared.network.receive(shared.now) {
            machines[usize::from(to.0) - 1].receive(from, message);
        }
        for machine in &mut *machines {
            if matches!(machine.life, Life::Down(until) if until <= shared.now) {
                machine.start(shared);
            }
            machine.go_on(shared);
        }
        for attempt in shared.truth.take_lost() {
            let is_known = machines.iter().any(|machine| machine.may_know(attempt));
            assert!(!is_known, "{attempt:?} was given up too early");
        }
        if shared.dice.roll(5) == 0 {
            let machine = usize::try_from(shared.dice.roll(3)).unwrap();
            machines[machine].serve(shared);
        }
        if shared.dice.roll(100) == 0 {
            self.compare();
        }
    }

    fn compare(&mut self) {
        for machine in &mut self.machines {
            machine.compare(&self.shared.truth);
        }
    }

    /// Runs until nothing is left to do, and lets the time leap when all that is left is to wait.
    fn end(&mut self) {
        for _ in 0..PATIENCE {
            self.step();
            if self.shared.now < CALM {
                self.shared.now = CALM;
            }
            if !self.is_quiet() {
                continue;
            }
            match next_wake(&*self.shared.truth.state()).unwrap() {
                Some(Time(time)) => self.shared.now = self.shared.now.max(time / STEP * STEP),
                None => return,
            }
        }
        let tasks: Vec<_> = colossal_core::tasks(&*self.shared.truth.state()).collect();
        panic!("after all this time there is still {tasks:?}");
    }

    /// The machine that says that it leads, if there is just one.
    pub(crate) fn leader(&mut self) -> Option<NodeId> {
        let machines = self.machines.iter_mut();
        let mut leaders = machines.filter_map(|machine| {
            let id = machine.id;
            (machine.node()?.leader() == Some(id)).then_some(id)
        });
        leaders.next().filter(|_| leaders.next().is_none())
    }

    /// Whoever leads is well, once all had the time to say how they are.
    fn check_leader(&mut self) {
        for _ in 0..1_000 {
            self.step();
        }
        let leader = self.leader().unwrap();
        let leader = &self.machines[usize::from(leader.0) - 1];
        assert_eq!(leader.fitness(), Fitness::Fit, "{:?} leads", leader.id);
    }

    /// Whether nothing happens until something is due.
    fn is_quiet(&mut self) -> bool {
        let Shared {
            people,
            truth,
            provider,
            ..
        } = &self.shared;
        let has_tasks = colossal_core::tasks(&*truth.state())
            .any(|task| !matches!(task.unwrap(), colossal_core::Task::Wake(..)));
        let last = truth.last();
        let is_done = people.are_done() && crate::people::chores(truth, provider).is_empty();
        let mut nodes = self.machines.iter_mut().filter_map(Machine::node);
        !has_tasks && is_done && nodes.all(|node| node.applied() == last)
    }

    fn check_end(&mut self) {
        self.compare();
        self.shared.truth.check_end();
        for machine in &mut self.machines {
            let node = machine.node().unwrap();
            assert_eq!(node.unsaved().next(), None, "the log never hears of it");
        }
        for machine in &self.machines {
            let packed = self.check_history(machine);
            *self.shared.seen.entry("packed").or_default() += packed;
        }
    }

    /// What a machine has on disk of the log is what was applied. Returns how many of the records
    /// can't be read without the rows.
    fn check_history(&self, machine: &Machine) -> u64 {
        let mut found = BTreeMap::new();
        let path = machine.directory().join("journal");
        let history = colossal_log::history(&path, 0, 0, |entry| {
            if !entry.data.is_empty() {
                found.insert(RecordNumber(entry.index), entry.data);
            }
            Ok::<(), colossal_log::Error>(())
        });
        let history = history.unwrap();
        // The log on disk may not know yet that its last entries are committed.
        found.retain(|number, _| number.0 <= history.committed);
        let truth = &self.shared.truth;
        let mut state = State::new();
        let mut packed = 0;
        for number in truth.numbers().filter(|it| it.0 <= history.committed) {
            let (entry, _) = truth.entry(number);
            if let Some(bytes) = found.remove(&number) {
                let (stamp, record) = decode_record(&state, &mut &*bytes).unwrap();
                assert_eq!((entry.time, &entry.record), (stamp.time, &record));
                let (_, alone) = decode_record(&State::new(), &mut &*bytes).unwrap();
                packed += u64::from(alone != record);
            } else {
                assert!(history.gap.is_some(), "a machine's history has holes");
            }
            // It may be refused, as it was then.
            let _ = apply(&mut state, entry.clone());
        }
        assert!(
            found.is_empty(),
            "a machine has records that nobody applied"
        );
        packed
    }
}
