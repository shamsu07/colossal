//! What the core and the store cost together, on this machine's disk and without a network.
//!
//! `cargo test --release -p colossal-store --test cost -- --ignored --nocapture --test-threads 1`

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use colossal_core::testing::scripts::done;
use std::path::Path;
use std::process;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use colossal_core::{
    AgentId, AgentRef, BoundaryId, Caller, CodeVersion, Command, Digest, Effect, Entry, Key,
    Limits, Micros, NewAgent, Record, RecordNumber, Request, RequestId, Seed, Step, Task, Time,
    next_run,
};
use colossal_store::{
    Checkpoint, Log, Memory, OwnerCount, Received, Room, Store, Written, decode_record,
    encode_record,
};

/// What a node with 8 GB could give.
const MEMORY: Memory = Memory {
    changes: 1 << 30,
    cache: 1 << 30,
};

/// What the other thread does.
enum Aside {
    Write(Checkpoint),
    Drop(Written),
}

/// A node that keeps its log to itself, and a thread that writes its checkpoints.
struct Node {
    store: Store,
    number: u64,
    time: Time,
    aside: Sender<Aside>,
    written: Receiver<(Written, Duration)>,
    is_writing: bool,
    spent: Spent,
}

#[derive(Default)]
struct Spent {
    encode: Duration,
    decode: Duration,
    run: Duration,
    apply: Duration,
    finish: Duration,
    /// For room, until a checkpoint was written.
    wait: Duration,
    /// On the other thread.
    write: Duration,
    checkpoints: u32,
}

impl Node {
    fn open(directory: &Path, last: u64) -> Self {
        let log = Log {
            id: 1,
            trimmed: RecordNumber(0),
            last: RecordNumber(last),
        };
        let (aside, work) = channel();
        let (to_finish, written) = channel();
        thread::spawn(move || {
            for it in work {
                match it {
                    Aside::Write(checkpoint) => {
                        let start = Instant::now();
                        let written = checkpoint.write().unwrap();
                        to_finish.send((written, start.elapsed())).unwrap();
                    }
                    Aside::Drop(written) => drop(written),
                }
            }
        });
        Self {
            store: Store::open(directory, log, MEMORY).unwrap(),
            number: last,
            time: Time(1_798_329_540_000),
            aside,
            written,
            is_writing: false,
            spent: Spent::default(),
        }
    }

    /// Takes a record through everything but the log and the network.
    fn accept(&mut self, record: &Record) -> Vec<Task> {
        self.make_room();
        self.number += 1;
        let start = Instant::now();
        let mut bytes = Vec::new();
        encode_record(OwnerCount(1), self.time, record, &mut bytes);
        let encoded = Instant::now();
        let (stamp, record) = decode_record(&mut &*bytes).unwrap();
        let entry = Entry {
            number: RecordNumber(self.number),
            time: stamp.time,
            record,
        };
        let decoded = Instant::now();
        let applied = self.store.apply(entry).unwrap();
        self.spent.encode += encoded - start;
        self.spent.decode += decoded - encoded;
        self.spent.apply += decoded.elapsed();
        applied.tasks
    }

    fn make_room(&mut self) {
        match self.store.room() {
            Room::Enough => {}
            Room::Low => self.checkpoint(),
            Room::None => self.finish(),
        }
        if let Ok(written) = self.written.try_recv() {
            self.finish_with(written);
        }
    }

    fn checkpoint(&mut self) {
        if let Some(checkpoint) = self.store.checkpoint().unwrap() {
            self.aside.send(Aside::Write(checkpoint)).unwrap();
            self.is_writing = true;
        }
    }

    fn finish(&mut self) {
        if self.is_writing {
            let start = Instant::now();
            let written = self.written.recv().unwrap();
            self.spent.wait += start.elapsed();
            self.finish_with(written);
        }
    }

    fn finish_with(&mut self, (written, took): (Written, Duration)) {
        let start = Instant::now();
        self.store.finish(&written).unwrap();
        self.aside.send(Aside::Drop(written)).unwrap();
        self.is_writing = false;
        self.spent.finish += start.elapsed();
        self.spent.write += took;
        self.spent.checkpoints += 1;
    }

    /// Writes all that changed.
    fn settle(&mut self) {
        self.finish();
        self.checkpoint();
        self.finish();
    }

    /// Writes what is left first, so that its cost counts too.
    fn report(&mut self, what: &str, count: u64, took: Duration) {
        let wait = self.spent.wait;
        self.settle();
        let spent = std::mem::take(&mut self.spent);
        let rate = f64::from(u32::try_from(count).unwrap()) / took.as_secs_f64();
        println!("{what}: {rate:.0} a second");
        let each = |part: Duration| part / u32::try_from(count).unwrap();
        println!(
            "  each: encode {:?}, decode {:?}, run {:?}, apply {:?}, finish {:?}, wait {:?}",
            each(spent.encode),
            each(spent.decode),
            each(spent.run),
            each(spent.apply),
            each(spent.finish),
            each(wait),
        );
        println!(
            "  on the other thread: {:?} each, {} checkpoints",
            each(spent.write),
            spent.checkpoints
        );
    }
}

/// Ids are hashes, so that they are spread over all partitions.
fn id(agent: u64) -> AgentId {
    let mut mixed = u128::from(agent + 1).wrapping_mul(0x2d35_8dcc_aa6c_78a5_9e37_79b9_7f4a_7c15);
    mixed ^= mixed >> 61;
    AgentId(mixed.wrapping_mul(0xda94_2042_e4dd_58b5_d134_2543_de82_ef95))
}

fn request(time: Time, nonce: u64) -> Request {
    Request {
        caller: Caller(nonce % 100),
        id: RequestId { made: time, nonce },
        digest: Digest([7; 32]),
    }
}

/// Makes boundaries three deep, and agents that have done their first turn and sleep.
fn make_agents(node: &mut Node, agents: u64) -> Vec<AgentRef> {
    for (id, parent) in [(0, None), (1, Some(0)), (2, Some(1))] {
        let request = request(node.time, u64::MAX - id);
        let command = Command::MakeBoundary {
            id: BoundaryId(id),
            parent: parent.map(BoundaryId),
            limits: Limits::NONE,
        };
        node.accept(&Record::Outside { request, command });
    }
    let mut all = Vec::new();
    for agent in 0..agents {
        let new = NewAgent {
            id: id(agent),
            boundary: BoundaryId(2),
            code: CodeVersion(1),
            text: b"wake up".to_vec(),
        };
        let request = request(node.time, agent);
        let command = Command::MakeAgent(new);
        node.accept(&Record::Outside { request, command });
        let agent = AgentRef {
            id: id(agent),
            birth: RecordNumber(node.number),
        };
        step(node, agent, vec![]);
        all.push(agent);
    }
    all
}

/// Runs the agent's next step, which does this and ends its turn.
fn step(node: &mut Node, agent: AgentRef, effects: Vec<Effect>) {
    let start = Instant::now();
    let run = next_run(node.store.rows(), agent, node.time, Seed([7; 32]));
    let input = run.unwrap().unwrap().next;
    node.spent.run += start.elapsed();
    node.accept(&Record::Step(Step {
        agent,
        turn: input.turn,
        step: input.step,
        given: input.given,
        events: u32::try_from(input.events.len()).unwrap(),
        ran: Micros(100),
        digest: Digest([7; 32]),
        result: done(effects),
    }));
}

fn message(node: &mut Node, agent: AgentRef, nonce: u64) {
    let request = request(node.time, nonce);
    let (to, text) = (agent.id, vec![b'm'; 100]);
    let command = Command::Message { to, text };
    node.accept(&Record::Outside { request, command });
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn messages_and_steps() {
    let agents = 100_000;
    let directory = tempfile::tempdir().unwrap();
    let mut node = Node::open(directory.path(), 0);
    let start = Instant::now();
    let all = make_agents(&mut node, agents);
    node.report("agents made, with a step each", agents, start.elapsed());

    let count = 1_000_000;
    let picked = |number| all[usize::try_from(number * 7_919 % agents).unwrap()];
    let start = Instant::now();
    for number in 0..count {
        message(&mut node, picked(number), agents + number);
        // A step takes a while, and other agents get messages meanwhile.
        if let Some(number) = number.checked_sub(1_000) {
            step(&mut node, picked(number), vec![]);
        }
    }
    node.report("messages, with a step for each", count, start.elapsed());
    for number in count - 1_000..count {
        step(&mut node, picked(number), vec![]);
    }
    node.spent = Spent::default();

    let start = Instant::now();
    for number in 0..count {
        message(&mut node, picked(number), agents + count + number);
    }
    node.report("messages alone", count, start.elapsed());

    let start = Instant::now();
    for agent in &all {
        let value = Effect::Set {
            name: "notes".into(),
            value: vec![b'v'; 1_000],
        };
        step(&mut node, *agent, vec![value]);
    }
    node.report("steps, each with ten messages", agents, start.elapsed());
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn a_million_sleeping_agents() {
    let agents = 1_000_000;
    let directory = tempfile::tempdir().unwrap();
    let mut node = Node::open(directory.path(), 0);
    make_agents(&mut node, agents);
    node.spent = Spent::default();
    // The requests are forgotten after an hour.
    node.time.0 += 2 * 3_600_000;
    let start = Instant::now();
    while node.accept(&Record::Tick).is_empty() {
        if colossal_core::tasks(node.store.rows()).next().is_none() {
            break;
        }
    }
    node.report("requests forgotten", agents, start.elapsed());
    let log = Log {
        id: 1,
        trimmed: RecordNumber(0),
        last: RecordNumber(node.number),
    };
    let on_disk = |directory: &Path| {
        let bytes = std::fs::metadata(directory.join("state.redb"))
            .unwrap()
            .len();
        bytes / agents
    };
    println!(
        "{agents} agents: {} bytes of file each",
        on_disk(directory.path())
    );

    let copied = tempfile::tempdir().unwrap();
    let mut to = Store::open(copied.path(), log, MEMORY).unwrap();
    let start = Instant::now();
    let mut incoming = to.receive().unwrap();
    let mut sent = 0;
    for piece in node.store.copy().unwrap() {
        let piece = piece.unwrap();
        sent += piece.len();
        match incoming.take(&piece).unwrap() {
            Received::Part(rest) => incoming = *rest,
            Received::Whole(whole) => {
                to.replace(whole).unwrap();
                break;
            }
        }
    }
    let took = start.elapsed();
    println!(
        "copied in {took:?}, {} bytes sent and {} of file each",
        sent / 1_000_000,
        on_disk(copied.path())
    );
    drop((node, to));
    for how in ["after it was closed", "after a crash"] {
        println!(
            "opened {how}: {}",
            open_elsewhere(directory.path(), log.last)
        );
    }
}

/// Opens the state in a process of its own, which ends without closing it.
fn open_elsewhere(directory: &Path, last: RecordNumber) -> String {
    let output = process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "opened", "--nocapture"])
        .env("COLOSSAL_STATE", directory)
        .env("COLOSSAL_LAST", last.0.to_string())
        .output()
        .unwrap();
    let output = String::from_utf8(output.stdout).unwrap();
    let line = output.lines().find(|line| line.contains("KB"));
    line.unwrap().to_owned()
}

#[test]
#[ignore = "a part of a_million_sleeping_agents"]
fn opened() {
    let Ok(directory) = std::env::var("COLOSSAL_STATE") else {
        return;
    };
    let last = std::env::var("COLOSSAL_LAST").unwrap().parse().unwrap();
    let before = resident();
    let start = Instant::now();
    let node = Node::open(Path::new(&directory), last);
    let took = start.elapsed();
    let agent = node.store.rows().get(&Key::Address(id(5)));
    assert!(agent.unwrap().is_some());
    println!("{took:?}, {} KB of memory more", resident() - before);
    std::process::exit(0);
}

/// The kilobytes of memory that this process has.
fn resident() -> u64 {
    let id = std::process::id().to_string();
    let output = process::Command::new("ps")
        .args(["-o", "rss=", "-p", &id])
        .output();
    let output = String::from_utf8(output.unwrap().stdout).unwrap();
    output.trim().parse().unwrap()
}
