//! A machine: a node with its disk, workers and gateways, and what they have under way.

use std::collections::BTreeSet;
use std::mem;

use colossal_core::testing::Dice;
use colossal_core::testing::scripts::build;
use colossal_core::{Attempt, Evidence, GatewayId, Record, Reply, Time, reply};
use colossal_node::{Action, Chore, Config, Error, Fitness, Job, Message, Node, NodeId, Ran};
use colossal_store::Memory;
use colossal_store::faults::SimulatedDisk;
use tempfile::TempDir;

use crate::agents::{self, CALM};
use crate::cluster::Shared;
use crate::gateways::Gateways;
use crate::people;
use crate::truth::Truth;

const WORKERS: usize = 3;
const WRITERS: usize = 3;

pub(crate) struct Machine {
    pub(crate) id: NodeId,
    config: Config,
    directory: TempDir,
    disk: SimulatedDisk,
    pub(crate) life: Life,
    /// The engine of its release, which may be another one after a restart.
    engine: u8,
    fitness: Fitness,
    /// How far its clock is ahead, in milliseconds.
    pub(crate) ahead: u64,
    /// How long its disk may take for one thing, in milliseconds.
    pub(crate) latency: u64,
    /// What its disk does, and when that is done.
    chores: Vec<(u64, Chore)>,
    jobs: Vec<(u64, Job)>,
    gateways: Gateways,
    /// Those that died, and a caller may not know it yet.
    dead: Vec<GatewayId>,
    /// The attempts whose end the node has heard of.
    settled: BTreeSet<Attempt>,
    /// Whether its power fails in the middle of something soon.
    is_failing: bool,
    has_lost_disk: bool,
}

pub(crate) enum Life {
    Runs(Box<Node>),
    /// Until then.
    Down(u64),
}

/// How a machine stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// Its process dies. What was written stays.
    Kill,
    /// Its disk forgets what it wasn't told to keep.
    PowerCut,
}

impl Machine {
    pub(crate) fn new(id: NodeId, members: &BTreeSet<NodeId>, dice: &mut Dice) -> Self {
        let config = Config {
            id,
            members: members.clone(),
            memory: Memory {
                changes: dice.pick(&[20_000, 100_000, 10 << 20]),
                cache: 1 << 20,
            },
            log: dice.pick(&[5_000, 50_000, 1 << 20]),
            history: None,
            seed: [0; 32],
        };
        Self {
            id,
            config,
            directory: TempDir::new().unwrap(),
            disk: SimulatedDisk::default(),
            life: Life::Down(0),
            engine: 0,
            fitness: Fitness::Fit,
            ahead: dice.roll(500),
            latency: 10,
            chores: Vec::new(),
            jobs: Vec::new(),
            gateways: Gateways::default(),
            dead: Vec::new(),
            settled: BTreeSet::new(),
            is_failing: false,
            has_lost_disk: false,
        }
    }

    pub(crate) fn node(&mut self) -> Option<&mut Node> {
        match &mut self.life {
            Life::Runs(node) => Some(node),
            Life::Down(_) => None,
        }
    }

    pub(crate) fn directory(&self) -> &std::path::Path {
        self.directory.path()
    }

    fn clock(&self, now: u64) -> Time {
        Time(now + self.ahead)
    }

    pub(crate) fn start(&mut self, shared: &mut Shared) {
        for bytes in self.config.seed.chunks_mut(8) {
            bytes.copy_from_slice(&shared.dice.roll(u64::MAX).to_be_bytes());
        }
        if !shared.is_calm {
            self.engine = shared.dice.pick(&[0, 1]);
        }
        let config = self.config.clone();
        let node = Node::open_simulated(self.directory.path(), &self.disk, config);
        let mut node = match node {
            Ok(node) => node,
            Err(error) => {
                assert!(self.is_failing, "it doesn't open: {error}");
                return self.stop(End::PowerCut, shared.now, shared);
            }
        };
        node.set_time(self.clock(shared.now));
        self.life = Life::Runs(Box::new(node));
        self.set_fitness(self.fitness);
        self.compare(&shared.truth);
    }

    pub(crate) fn fitness(&self) -> Fitness {
        self.fitness
    }

    pub(crate) fn set_fitness(&mut self, fitness: Fitness) {
        self.fitness = fitness;
        if let Some(node) = self.node() {
            if fitness == Fitness::Full {
                node.shrink_history(u64::MAX);
            }
            node.set_fitness(fitness);
        }
    }

    pub(crate) fn compare(&self, truth: &Truth) {
        if let Life::Runs(node) = &self.life {
            truth.compare(node.rows(), node.applied(), self.is_failing);
        }
    }

    pub(crate) fn stop(&mut self, end: End, until: u64, shared: &mut Shared) {
        let end = if self.is_failing { End::PowerCut } else { end };
        let dice = &mut shared.dice;
        for (_, chore) in mem::take(&mut self.chores) {
            match (end, dice.roll(3)) {
                (_, 0) => {}
                (End::Kill, _) => drop(chore.run()),
                (End::PowerCut, 1) if chore.is_batch() => {
                    chore.lose_power(|| dice.roll(2) == 0).unwrap();
                }
                (End::PowerCut, _) => {
                    // The disk may stop in the middle of it.
                    let cut = self.disk.operations() + dice.roll(20);
                    self.disk.cut_power_after(cut);
                    drop(chore.run());
                }
            }
        }
        self.life = Life::Down(until);
        if end == End::PowerCut {
            self.disk = self.disk.after_power_cut(dice.roll(u64::MAX));
        }
        shared.note(match end {
            End::Kill => "kills",
            End::PowerCut => "power cuts",
        });
        self.jobs.clear();
        self.gateways = Gateways::default();
        self.dead.clear();
        self.settled.clear();
        self.is_failing = false;
        shared.people.hang_up(self.id);
    }

    /// Whether it has all that it ever had to have.
    pub(crate) fn is_whole(&self) -> bool {
        !self.has_lost_disk && !colossal_node::is_new(self.directory()).unwrap()
    }

    /// Its disk dies while it is down, and it gets an empty one.
    pub(crate) fn lose_disk(&mut self) {
        self.directory = TempDir::new().unwrap();
        self.disk = SimulatedDisk::default();
        self.has_lost_disk = true;
    }

    pub(crate) fn receive(&mut self, from: NodeId, message: Message) {
        if let Some(node) = self.node() {
            node.receive(from, message);
        }
    }

    pub(crate) fn freeze_gateways(&mut self, until: u64, dice: &mut Dice) {
        self.gateways.freeze(dice, until);
    }

    pub(crate) fn thaw_gateways(&mut self) {
        self.gateways.thaw();
    }

    pub(crate) fn kill_any_gateway(&mut self, dice: &mut Dice) {
        let ids = self.gateways.ids();
        if !ids.is_empty() {
            self.kill_gateway(dice.pick(&ids));
        }
    }

    fn kill_gateway(&mut self, id: Option<GatewayId>) {
        let Life::Runs(node) = &mut self.life else {
            return;
        };
        let lost = self.gateways.kill(id);
        if let Some(id) = id {
            self.dead.push(id);
            node.gateway_ended(id);
        } else {
            for attempt in lost {
                node.settled(attempt, Evidence::Lost);
            }
        }
    }

    /// Does all that is due by now, and what comes of it.
    pub(crate) fn go_on(&mut self, shared: &mut Shared) {
        let clock = self.clock(shared.now);
        let Life::Runs(node) = &mut self.life else {
            return;
        };
        node.set_time(clock);
        if (shared.now + u64::from(self.id.0) * 30).is_multiple_of(100) {
            node.tick();
        }
        for (_, chore) in self.chores.extract_if(.., |(at, _)| *at <= shared.now) {
            node.did(chore.run());
        }
        for (_, job) in self.jobs.extract_if(.., |(at, _)| *at <= shared.now) {
            let ran = match shared.dice.roll(200) {
                _ if shared.is_calm => agents::run(&job.run, self.engine),
                0 => Ran::Crashed,
                1 => Ran::Diverged {
                    build: build(self.engine),
                },
                2..8 => Ran::NotRun,
                _ => agents::run(&job.run, self.engine),
            };
            node.ran(job.id, ran);
        }
        let Shared {
            dice,
            truth,
            provider,
            ..
        } = shared;
        let learnt = self
            .gateways
            .go_on((shared.now, clock), provider, truth, dice);
        let mut dying = Vec::new();
        for (id, attempt, evidence) in learnt {
            if evidence != Evidence::Lost {
                self.settled.insert(attempt);
            }
            node.settled(attempt, evidence);
            // What it said last must not be lost with it.
            if !shared.is_calm && shared.dice.roll(20) == 0 {
                dying.push(id);
            }
        }
        for id in dying {
            self.kill_gateway(id);
        }
        if let Err(error) = self.act(shared) {
            assert!(self.is_failing, "nothing was wrong, and yet: {error}");
            let again = self.node().map(Node::take_actions);
            assert!(matches!(again, Some(Err(Error::Stopped))), "it went on");
            shared.note("failures");
            self.stop(End::PowerCut, shared.now, shared);
        }
    }

    /// Has its disk fail within so many operations.
    pub(crate) fn fail_after(&mut self, operations: u64) {
        self.is_failing = true;
        let cut = self.disk.operations() + operations;
        self.disk.cut_power_after(cut);
    }

    pub(crate) fn stop_failing(&mut self, shared: &mut Shared) {
        if self.is_failing {
            self.stop(End::PowerCut, 0, shared);
        }
    }

    /// Whether what became of this `once` call is known here, or may still be.
    pub(crate) fn may_know(&self, attempt: Attempt) -> bool {
        self.settled.contains(&attempt) || self.gateways.have(attempt)
    }

    fn act(&mut self, shared: &mut Shared) -> Result<(), Error> {
        let Life::Runs(node) = &mut self.life else {
            return Ok(());
        };
        let actions = node.take_actions()?;
        let history = node.take_history();
        node.check()?;
        if self.has_lost_disk && node.waits_for().is_none() {
            self.has_lost_disk = false;
            *shared.seen.entry("refilled").or_default() += 1;
        }
        let claims = history.iter().filter_map(|entry| match entry.record {
            Record::Claim { attempt, gateway } => Some((entry.number, attempt, gateway)),
            _ => None,
        });
        let claims: Vec<_> = claims.collect();
        shared.truth.take(history);
        for (number, attempt, gateway) in claims {
            let is_sent = |it: &Action| matches!(it, Action::Call(it) if it.attempt == attempt);
            let is_its = self.gateways.ids().contains(&Some(gateway));
            if is_its && shared.truth.entry(number).1.is_ok() && !actions.iter().any(is_sent) {
                shared.note("late claims");
            }
        }
        for action in actions {
            self.take(action, shared);
        }
        let Life::Runs(node) = &mut self.life else {
            return Ok(());
        };
        let end = |dice: &mut Dice, most: u64| shared.now + 1 + dice.roll(most);
        while self.chores.iter().filter(|(_, it)| it.is_batch()).count() < WRITERS
            && let Some(batch) = node.take_batch()?
        {
            let end = end(&mut shared.dice, self.latency);
            self.chores.push((end, batch));
        }
        while self.jobs.len() < WORKERS
            && let Some(job) = node.take_job()?
        {
            let agent = job.run.next.agent;
            let is_same = |(_, other): &(u64, Job)| other.run.next.agent == agent;
            assert!(!self.jobs.iter().any(is_same), "{agent} runs twice");
            self.jobs.push((end(&mut shared.dice, 100), job));
        }
        Ok(())
    }

    fn take(&mut self, action: Action, shared: &mut Shared) {
        let Life::Runs(node) = &mut self.life else {
            return;
        };
        let (now, dice) = (shared.now, &mut shared.dice);
        match action {
            Action::Tell(to, message) => {
                shared.network.send((self.id, to), &message, now, dice);
            }
            Action::Answer(asker, answer) => {
                shared.people.hear(asker, answer, node, &shared.truth);
            }
            Action::Settled(caller, request) => {
                // A machine that was behind for long may have forgotten it since.
                let reply = reply(node.rows(), caller, request);
                assert!(reply.is_ok() || self.is_failing, "{reply:?}");
                if let Ok(Some((_, reply))) = reply {
                    assert_ne!(reply, Reply::Waiting, "{request:?}");
                    *shared.seen.entry("settled").or_default() += 1;
                }
            }
            Action::Forget(id) => self.jobs.retain(|(_, job)| job.id != id),
            Action::Claim(attempt) => {
                let living = self.gateways.any(dice).filter(|_| dice.roll(3) > 0);
                let gateway = match (living, self.dead.last()) {
                    (_, Some(dead)) if dice.roll(4) == 0 => *dead,
                    (Some(living), _) => living,
                    (None, _) => {
                        let gateway = node.name_gateway();
                        self.gateways.start(gateway);
                        gateway
                    }
                };
                node.claim(attempt, gateway);
                shared.claimant = Some(self.id);
            }
            Action::Call(errand) => self.gateways.send(errand, now + 1 + dice.roll(50)),
            Action::Stop(attempt) => self.gateways.stop(attempt),
            Action::Do(chore) => {
                shared
                    .seen
                    .entry(chore.name())
                    .and_modify(|it| *it += 1)
                    .or_insert(1);
                self.chores
                    .push((now + 1 + dice.roll(5 * self.latency), chore));
            }
        }
    }

    /// Lets people do what waits for them, and ask for something new.
    pub(crate) fn serve(&mut self, shared: &mut Shared) {
        let clock = self.clock(shared.now);
        let Life::Runs(node) = &mut self.life else {
            return;
        };
        let Shared {
            dice,
            truth,
            people,
            provider,
            ..
        } = shared;
        people.ask_again(self.id, node);
        if !shared.has_begun {
            if let Some(command) = people.begin_next() {
                people.ask(self.id, node, command.into(), clock);
            }
            return;
        }
        if clock < Time(CALM)
            && let Some(wish) = people.wish(truth, dice)
        {
            people.ask(self.id, node, wish, clock);
        }
        for wish in people::chores(truth, provider) {
            if shared.is_calm || dice.roll(3) == 0 {
                people.ask(self.id, node, wish, clock);
            }
        }
        people.read(self.id, node, truth);
    }
}
