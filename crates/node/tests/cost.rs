//! What a node costs, with three of them in one process that wait for no disk and no network:
//! `cargo test --release -p colossal-node --test cost -- --ignored --nocapture`.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use colossal_core::testing::scripts::{done, groundwork_in};
use colossal_core::{
    AgentId, BoundaryId, Caller, CodeVersion, Command, Digest, Effect, Limits, Micros, NewAgent,
    RecordNumber, Request, RequestId, Time,
};
use colossal_node::{Action, Answer, Asker, Config, Message, Node, NodeId, Ran, Submission};
use colossal_store::Memory;
use tempfile::TempDir;

const AGENTS: u64 = 10_000;
// What the groundwork makes. The first entry of the log is the leader's own.
const HOME: BoundaryId = BoundaryId::made_by(RecordNumber(3), 0);
const ROOM: BoundaryId = BoundaryId::made_by(RecordNumber(4), 0);
const CODE: CodeVersion = CodeVersion(5);
const NOW: Time = Time(1_798_329_540_000);

struct Cluster {
    nodes: BTreeMap<NodeId, Node>,
    _directories: Vec<TempDir>,
    answers: u64,
    asked: u64,
    /// What the leader took to apply records and to find what comes of them.
    leader: Duration,
}

impl Cluster {
    fn new() -> Self {
        colossal_log::faults::skip_syncs();
        let members: BTreeSet<_> = [1, 2, 3].map(NodeId).into();
        let directories: Vec<_> = (0..3).map(|_| TempDir::new().unwrap()).collect();
        let open = |(&id, directory): (&NodeId, &TempDir)| {
            let config = Config {
                id,
                members: members.clone(),
                memory: Memory {
                    changes: 1 << 30,
                    cache: 256 << 20,
                },
                log: 256 << 20,
                history: None,
                seed: [7; 32],
            };
            let mut node = Node::open(directory.path(), config).unwrap();
            node.set_time(NOW);
            (id, node)
        };
        let nodes = members.iter().zip(&directories).map(open).collect();
        let mut cluster = Self {
            nodes,
            _directories: directories,
            answers: 0,
            asked: 0,
            leader: Duration::ZERO,
        };
        while cluster.leader().leader() != Some(NodeId(1)) {
            cluster.leader().tick();
            cluster.settle();
        }
        for command in groundwork_in(Limits::NONE, HOME, ROOM) {
            cluster.submit(command);
            cluster.settle();
        }
        cluster
    }

    fn leader(&mut self) -> &mut Node {
        self.nodes.get_mut(&NodeId(1)).unwrap()
    }

    fn submit(&mut self, command: Command) {
        self.asked += 1;
        let asker = Asker(self.asked);
        let request = Request {
            caller: Caller(1),
            id: RequestId {
                made: NOW,
                nonce: self.asked,
            },
            digest: Digest([0; 32]),
        };
        let submission = Submission { request, command };
        self.leader().submit(asker, submission);
    }

    /// Passes messages on and writes batches until everything is applied everywhere.
    fn settle(&mut self) {
        loop {
            let mut told = Vec::new();
            let mut is_quiet = true;
            for (&id, node) in &mut self.nodes {
                let start = Instant::now();
                let actions = node.take_actions().unwrap();
                if id == NodeId(1) {
                    self.leader += start.elapsed();
                }
                for action in actions {
                    match action {
                        Action::Tell(to, message) => told.push((id, to, message.encode())),
                        Action::Answer(_, answer) => {
                            assert!(matches!(answer, Answer::Done(_)), "{answer:?}");
                            self.answers += 1;
                        }
                        Action::Do(chore) => node.did(chore.run()),
                        Action::Settled(..) => {}
                        Action::Forget(_)
                        | Action::Claim(_)
                        | Action::Call(_)
                        | Action::Stop(_) => panic!("nobody asked for {action:?}"),
                    }
                }
                while let Some(batch) = node.take_batch().unwrap() {
                    is_quiet = false;
                    node.did(batch.run());
                }
            }
            if is_quiet && told.is_empty() {
                return;
            }
            for (from, to, bytes) in told {
                let message = Message::decode(&bytes).unwrap();
                self.nodes.get_mut(&to).unwrap().receive(from, message);
            }
        }
    }

    /// Runs what there is to run, with a step that keeps 100 bytes. Returns how many there were,
    /// and what it took to look up what they need.
    fn run_steps(&mut self) -> (u64, Duration) {
        let mut steps = 0;
        let mut took = Duration::ZERO;
        loop {
            let start = Instant::now();
            let Some(job) = self.leader().take_job().unwrap() else {
                return (steps, took);
            };
            took += start.elapsed();
            steps += 1;
            let ran = Ran::Step {
                events: u32::try_from(job.run.next.events.len()).unwrap(),
                ran: Micros(100),
                digest: Digest([0; 32]),
                result: done(vec![Effect::Set {
                    name: "last".into(),
                    value: vec![b'v'; 100],
                }]),
            };
            self.leader().ran(job.id, ran);
        }
    }
}

#[test]
#[ignore = "a measurement"]
fn cost_of_records_through_three_nodes() {
    let mut cluster = Cluster::new();
    for id in 0..AGENTS {
        cluster.submit(Command::MakeAgent {
            boundary: HOME,
            new: NewAgent {
                id: AgentId(u128::from(id) << 110),
                code: CODE,
                text: Vec::new(),
            },
        });
    }
    cluster.settle();
    cluster.run_steps();
    cluster.settle();
    for batch in [1, 10, 100, 1_000] {
        let rounds = 40_000 / batch.max(4);
        let (mut steps, mut read) = (0, Duration::ZERO);
        cluster.leader = Duration::ZERO;
        let (start, answers) = (Instant::now(), cluster.answers);
        for _ in 0..rounds {
            for _ in 0..batch {
                let to = AgentId(u128::from(cluster.asked % AGENTS) << 110);
                let text = vec![b't'; 100];
                cluster.submit(Command::Message { to, text });
            }
            cluster.settle();
            let (ran, took) = cluster.run_steps();
            cluster.settle();
            steps += ran;
            read += took;
        }
        let took = start.elapsed();
        assert_eq!(cluster.answers - answers, rounds * batch);
        assert_eq!(steps, rounds * batch);
        let records = u32::try_from(2 * steps).unwrap();
        println!(
            "{batch:>5} at once: {:>6} records a second; {:.1?} for the leader to take in each, \
             {:.1?} to look up a job",
            u128::from(records) * 1_000_000 / took.as_micros(),
            cluster.leader / records,
            read / (records / 2),
        );
    }
}
