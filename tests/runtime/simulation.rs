//! Three nodes on a simulated network, in the manner of the simulators that test `FoundationDB` and
//! `TigerBeetle`. A seed drives every choice the test makes: how often messages are lost, repeated
//! and delayed, how long steps take, which nodes are cut off, crash and restart, and when clients
//! send and give up waiting. Safety is checked after every tick. Then the faults stop, and the
//! cluster must finish its work in bounded time, with every node agreeing, every event taken
//! exactly once and every partition led by the node it prefers.
//!
//! `COLOSSAL_SEEDS=n` runs seeds 0 to n - 1 instead of a few, and `COLOSSAL_SEED=s` runs seed s.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::net::{Ipv4Addr, SocketAddr};

use colossal::{Answer, Cluster, Node, Reply, Request, RequestId, Workers};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};

use super::*;

const NODES: [u64; 3] = [1, 2, 3];
/// Events each client sends, one at a time.
const EVENTS: u64 = 12;
/// What each event has relayed: big enough that partitions snapshot their state several times
/// a run, under the same faults as everything else.
const MESSAGE: usize = 40 << 10;
/// Ticks of faults.
const STORM: u64 = 1_500;
/// Ticks the cluster has to finish once the faults stop.
const SETTLE: u64 = 3_000;

#[test]
fn faults_neither_lose_nor_repeat_an_event() {
    let seeds = match (env::var("COLOSSAL_SEED"), env::var("COLOSSAL_SEEDS")) {
        (Ok(seed), _) => seed.parse().unwrap()..seed.parse::<u64>().unwrap() + 1,
        (_, Ok(seeds)) => 0..seeds.parse().unwrap(),
        _ => 0..5,
    };
    for seed in seeds {
        eprintln!("seed {seed}");
        Simulation::new(seed).run();
    }
}

/// How faulty a run's world is. Drawn from the seed, so that runs differ in kind as well as in
/// detail.
#[derive(Debug)]
struct Faults {
    /// Per hundred messages.
    lost: u64,
    repeated: u64,
    /// The most ticks a message takes.
    delay: u64,
    /// The most ticks a step takes, which may be longer than an election.
    slow: u64,
    /// Per thousand ticks.
    crashes: u64,
    cuts: u64,
    /// A waiting client sending again, per thousand ticks.
    impatience: u64,
}

struct Simulation {
    random: ChaCha20Rng,
    faults: Faults,
    calm: bool,
    dir: tempfile::TempDir,
    cluster: Cluster,
    agents: Vec<(AgentId, Vec<u8>)>,
    /// `None` while a node is down.
    nodes: BTreeMap<u64, Option<Node>>,
    /// Nodes cut off from the others.
    cut: BTreeSet<u64>,
    now: u64,
    flights: Vec<Flight>,
    workers: Workers,
    /// Steps running in workers.
    out: Vec<Out>,
    clients: Vec<Client>,
    connections: u64,
    /// Replies for connections no client holds.
    answers: BTreeMap<u64, Reply>,
    /// Who served each partition's lead in each term.
    leaders: BTreeMap<(Partition, u64), u64>,
}

struct Flight {
    at: u64,
    from: u64,
    to: u64,
    request: Request,
}

/// A step a node handed out, and when its answer comes back.
struct Out {
    at: u64,
    node: u64,
    answer: Answer,
}

/// Sends `EVENTS` events, one at a time, through a relay to a tally in the other partition. It sends
/// each again, under the same request id, until a leader says it has committed.
struct Client {
    relay: AgentId,
    tally: AgentId,
    handle: Handle,
    node: u64,
    request: RequestId,
    /// The connection and node of the request awaiting a reply.
    waiting: Option<(u64, u64)>,
    done: u64,
}

impl Simulation {
    #[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
    fn new(seed: u64) -> Self {
        let mut random = ChaCha20Rng::seed_from_u64(seed);
        let faults = Faults {
            lost: random.next_u64() % 20,
            repeated: random.next_u64() % 10,
            delay: 1 + random.next_u64() % 10,
            slow: 1 + random.next_u64() % 30,
            crashes: random.next_u64() % 20,
            cuts: random.next_u64() % 20,
            impatience: random.next_u64() % 20,
        };
        eprintln!("{faults:?}");
        let address = |id: u64| SocketAddr::from((Ipv4Addr::LOCALHOST, u16::try_from(id).unwrap()));
        let cluster = Cluster {
            nodes: NODES.iter().map(|&id| (id, address(id))).collect(),
            depth: 1,
        };
        // A relay and a tally in each partition.
        let held = |partition: Partition, nth| {
            (1..)
                .map(AgentId)
                .filter(|&id| partition.holds(id))
                .nth(nth)
                .unwrap()
        };
        let partitions: Vec<Partition> = Partition::all(1).collect();
        let (left, right) = (partitions[0], partitions[1]);
        let routes = [
            (held(left, 0), held(right, 1)),
            (held(right, 0), held(left, 1)),
        ];
        let mut agents = Vec::new();
        for (relay, tally) in routes {
            agents.push((relay, super::relay()));
            agents.push((tally, super::tally()));
        }
        let mut simulation = Self {
            random,
            faults,
            calm: true,
            dir: tempfile::tempdir().unwrap(),
            cluster,
            agents,
            nodes: BTreeMap::new(),
            cut: BTreeSet::new(),
            now: 0,
            flights: Vec::new(),
            workers: Workers::new(Path::new(WORKER)),
            out: Vec::new(),
            clients: Vec::new(),
            connections: 0,
            answers: BTreeMap::new(),
            leaders: BTreeMap::new(),
        };
        for id in NODES {
            simulation.start(id);
        }
        for (relay, tally) in routes {
            let Reply::Granted(handle) = simulation.ask(&Request::Grant {
                holder: relay,
                target: tally,
            }) else {
                panic!("no grant");
            };
            let request = simulation.fresh();
            simulation.clients.push(Client {
                relay,
                tally,
                handle,
                node: NODES[0],
                request,
                waiting: None,
                done: 0,
            });
        }
        simulation
    }

    fn run(mut self) {
        self.calm = false;
        for _ in 0..STORM {
            self.tick();
        }

        // The faults stop: every node is up and reachable, and nothing is lost.
        self.calm = true;
        self.cut.clear();
        for id in NODES {
            if self.nodes[&id].is_none() {
                self.start(id);
            }
        }
        let mut settled = 0;
        while !self.is_finished() {
            settled += 1;
            assert!(
                settled < SETTLE,
                "not finished {SETTLE} ticks after the faults stopped: {}",
                self.report()
            );
            self.tick();
        }
        eprintln!("{} terms led", self.leaders.len());
        for client in &self.clients {
            let tally = self.tally(NODES[0], client.tally);
            assert_eq!(tally, EVENTS, "events counted, of {EVENTS} sent");
        }

        // Every step a node journaled runs again to the same outcome, up to any gap in its history.
        let agents = self.agents.iter();
        let agents: Vec<_> = agents
            .map(|(agent, wasm)| (*agent, TENANT, Template::new(wasm)))
            .collect();
        let mut workers = Workers::new(Path::new(WORKER));
        for id in NODES {
            let path = self.dir.path().join(id.to_string()).join("journal");
            for partition in Partition::all(1) {
                let replay = replay(&path, partition, &agents, &mut workers).unwrap();
                let diverged = replay.diverged.iter().map(ToString::to_string);
                let diverged: Vec<_> = diverged.collect();
                assert!(diverged.is_empty(), "node {id}: {diverged:#?}");
            }
        }
    }

    fn start(&mut self, id: u64) {
        let dir = self.dir.path().join(id.to_string());
        let mut node = Node::open(&dir, id, self.cluster.clone()).unwrap();
        for (agent, wasm) in &self.agents {
            node.add(*agent, TENANT, &Template::new(wasm)).unwrap();
        }
        self.nodes.insert(id, Some(node));
    }

    fn pick(&mut self, n: u64) -> u64 {
        self.random.next_u64() % n
    }

    fn tick(&mut self) {
        self.now += 1;
        if !self.calm {
            self.strike();
        }
        for client in 0..self.clients.len() {
            self.send(client);
        }
        let mut order = NODES.to_vec();
        self.shuffle(&mut order);
        for &id in &order {
            if let Some(node) = self.node(id) {
                node.tick().unwrap();
            }
        }
        let now = self.now;
        let mut due: Vec<Flight> = self
            .flights
            .extract_if(.., |flight| flight.at <= now)
            .collect();
        self.shuffle(&mut due);
        for flight in due {
            let reachable = !self.cut.contains(&flight.from) && !self.cut.contains(&flight.to);
            if reachable && let Some(node) = self.node(flight.to) {
                node.receive(0, flight.request).unwrap();
            }
        }
        let mut answered: Vec<Out> = self.out.extract_if(.., |out| out.at <= now).collect();
        self.shuffle(&mut answered);
        for out in answered {
            if let Some(node) = self.node(out.node) {
                node.finish(out.answer);
            }
        }
        for id in order {
            self.drain(id);
        }
        self.check();
    }

    /// Crashes, restarts, cuts and heals.
    fn strike(&mut self) {
        let id = NODES[usize::try_from(self.pick(3)).unwrap()];
        if self.pick(1_000) < self.faults.crashes && self.nodes[&id].is_some() {
            self.nodes.insert(id, None);
            for client in &mut self.clients {
                if client.waiting.is_some_and(|(_, node)| node == id) {
                    client.waiting = None;
                }
            }
        } else if self.nodes[&id].is_none() && self.pick(50) == 0 {
            self.start(id);
        }
        if self.pick(1_000) < self.faults.cuts {
            self.cut.insert(id);
        } else if self.pick(100) == 0 {
            self.cut.clear();
        }
    }

    /// Sends a client's request, unless it is waiting on an answer and patient.
    fn send(&mut self, index: usize) {
        let impatient = !self.calm && self.pick(1_000) < self.faults.impatience;
        if impatient {
            self.clients[index].node = NODES[usize::try_from(self.pick(3)).unwrap()];
        }
        let client = &self.clients[index];
        if client.done == EVENTS || client.waiting.is_some() && !impatient {
            return;
        }
        let (node, request) = (
            client.node,
            Request::Send {
                request: client.request,
                agent: client.relay,
                event: forward(client.handle, &vec![b'x'; MESSAGE]),
            },
        );
        self.connections += 1;
        let connection = self.connections;
        if let Some(target) = self.node(node) {
            target.receive(connection, request).unwrap();
            self.clients[index].waiting = Some((connection, node));
        } else {
            self.clients[index].node = NODES[usize::try_from(self.pick(3)).unwrap()];
        }
    }

    /// Takes what node `id` has produced, and sends it over the faulty network.
    fn drain(&mut self, id: u64) {
        let Some(node) = self.node(id) else {
            return;
        };
        let jobs = node.take_jobs().unwrap();
        assert!(
            node.propose().unwrap().is_empty(),
            "no agent here makes calls"
        );
        let messages = node.take_messages();
        let replies = node.take_replies();
        for job in jobs {
            let answer = self.workers.run(job).unwrap();
            let took = if self.calm {
                1
            } else {
                1 + self.pick(self.faults.slow)
            };
            self.out.push(Out {
                at: self.now + took,
                node: id,
                answer,
            });
        }
        for (to, request) in messages {
            let copies = if self.calm {
                1
            } else if self.pick(100) < self.faults.lost {
                0
            } else if self.pick(100) < self.faults.repeated {
                2
            } else {
                1
            };
            for _ in 0..copies {
                let delay = if self.calm {
                    1
                } else {
                    1 + self.pick(self.faults.delay)
                };
                self.flights.push(Flight {
                    at: self.now + delay,
                    from: id,
                    to,
                    request: request.clone(),
                });
            }
        }
        for (connection, reply) in replies {
            self.reply(connection, reply);
        }
    }

    fn reply(&mut self, connection: u64, reply: Reply) {
        let Some(index) = self.clients.iter().position(|client| {
            client
                .waiting
                .is_some_and(|(waiting, _)| waiting == connection)
        }) else {
            self.answers.insert(connection, reply);
            return;
        };
        self.clients[index].waiting = None;
        match reply {
            Reply::Done => {
                self.clients[index].done += 1;
                self.clients[index].request = self.fresh();
            }
            Reply::Unknown | Reply::NotLeader(None) => {
                self.clients[index].node = NODES[usize::try_from(self.pick(3)).unwrap()];
            }
            Reply::NotLeader(Some(leader)) => self.clients[index].node = leader,
            reply @ (Reply::Granted(_)
            | Reply::State(_)
            | Reply::Failed(_)
            | Reply::Busy
            | Reply::Pending
            | Reply::Preview(_)
            | Reply::Calls(_)) => {
                panic!("unexpected {reply:?}")
            }
        }
    }

    /// Asks the cluster until a leader answers.
    fn ask(&mut self, request: &Request) -> Reply {
        let mut node = NODES[0];
        for _ in 0..SETTLE {
            self.connections += 1;
            let connection = self.connections;
            self.node(node)
                .unwrap()
                .receive(connection, request.clone())
                .unwrap();
            let reply = loop {
                self.tick();
                if let Some(reply) = self.answers.remove(&connection) {
                    break reply;
                }
            };
            match reply {
                Reply::NotLeader(Some(leader)) => node = leader,
                Reply::NotLeader(None) => {
                    for _ in 0..10 {
                        self.tick();
                    }
                }
                reply => return reply,
            }
        }
        panic!("no leader answered");
    }

    /// Raft's election safety: once a node serves a partition's lead in a term, no other does.
    fn check(&mut self) {
        for (&id, node) in &self.nodes {
            let Some(node) = node else {
                continue;
            };
            for partition in Partition::all(1) {
                if let Some(term) = node.serves(partition) {
                    let leader = *self.leaders.entry((partition, term)).or_insert(id);
                    assert_eq!(leader, id, "two leaders of {partition:?} in term {term}");
                }
            }
        }
    }

    /// Every client has heard that all its events committed, every node agrees on every agent, each
    /// tally has counted them all, and leaders have spread out.
    fn is_finished(&mut self) -> bool {
        if self.clients.iter().any(|client| client.done < EVENTS) {
            return false;
        }
        let mut preferred = Partition::all(1).zip(NODES);
        if preferred.any(|(partition, id)| self.node(id).unwrap().serves(partition).is_none()) {
            return false;
        }
        let agents: Vec<AgentId> = self.agents.iter().map(|(agent, _)| *agent).collect();
        for agent in agents {
            let states: BTreeSet<_> = NODES
                .iter()
                .map(|&id| self.node(id).unwrap().state(agent).ok())
                .collect();
            if states.len() > 1 {
                return false;
            }
        }
        self.clients
            .iter()
            .all(|client| self.tally(NODES[0], client.tally) >= EVENTS)
    }

    fn report(&self) -> String {
        let mut report = Vec::new();
        for client in &self.clients {
            let tallies: Vec<u64> = NODES
                .iter()
                .map(|&id| self.tally(id, client.tally))
                .collect();
            report.push(format!(
                "{} of {EVENTS} acknowledged, tallies {tallies:?}",
                client.done
            ));
        }
        report.push(format!("led by {:?}", self.leaders));
        report.join("; ")
    }

    fn tally(&self, id: u64, agent: AgentId) -> u64 {
        let node = self.nodes[&id].as_ref().unwrap();
        let state = node.state(agent).ok();
        let tally = state
            .as_ref()
            .and_then(|state| state.get("tally"))
            .map_or(0, String::len);
        u64::try_from(tally).unwrap()
    }

    fn fresh(&mut self) -> RequestId {
        let [high, low] = [self.random.next_u64(), self.random.next_u64()].map(u128::from);
        RequestId(high << 64 | low)
    }

    fn node(&mut self, id: u64) -> Option<&mut Node> {
        self.nodes.get_mut(&id)?.as_mut()
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = usize::try_from(self.pick(u64::try_from(i).unwrap() + 1)).unwrap();
            items.swap(i, j);
        }
    }
}
