//! A node that keeps its log to itself.

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use colossal_core::testing::scripts::done;
use colossal_core::{
    AgentId, AgentRef, Caller, Digest, Effect, Entry, Micros, Record, RecordNumber, Request,
    RequestId, Seed, Step, StepResult, Task, Time, next_input,
};
use colossal_store::{
    Checkpoint, Log, Memory, OwnerCount, Room, Store, Written, decode_record, encode_record,
};

/// What a node with 8 GB could give.
pub(crate) const MEMORY: Memory = Memory {
    changes: 1 << 30,
    cache: 1 << 30,
};

/// What the other thread does.
enum Aside {
    Write(Checkpoint),
    Drop(Written),
}

/// A node that keeps its log to itself, and a thread that writes its checkpoints.
pub(crate) struct Node {
    pub(crate) store: Store,
    pub(crate) number: u64,
    pub(crate) time: Time,
    aside: Sender<Aside>,
    written: Receiver<(Written, Duration)>,
    is_writing: bool,
    pub(crate) spent: Spent,
}

#[derive(Default)]
pub(crate) struct Spent {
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
    pub(crate) fn open(directory: &Path, last: u64) -> Self {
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
    pub(crate) fn accept(&mut self, record: &Record) -> Vec<Task> {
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
    pub(crate) fn settle(&mut self) {
        self.finish();
        self.checkpoint();
        self.finish();
    }

    /// Writes what is left first, so that its cost counts too.
    pub(crate) fn report(&mut self, what: &str, count: u64, took: Duration) {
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

/// Of an agent without a client or a customer.
pub(crate) fn id(agent: u64) -> AgentId {
    AgentId(u128::from((agent + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)))
}

pub(crate) fn request(time: Time, nonce: u64) -> Request {
    Request {
        caller: Caller(nonce % 100),
        id: RequestId { made: time, nonce },
        digest: Digest([7; 32]),
    }
}

/// Runs the agent's next step, which does this and ends its turn.
pub(crate) fn step(node: &mut Node, agent: AgentRef, effects: Vec<Effect>) {
    let record = next_step(node, agent, done(effects));
    node.accept(&record);
}

/// The record of the agent's next step, with this result.
pub(crate) fn next_step(node: &mut Node, agent: AgentRef, result: StepResult) -> Record {
    let start = Instant::now();
    let input = next_input(node.store.rows(), agent, node.time, Seed([7; 32]));
    let input = input.unwrap().unwrap();
    node.spent.run += start.elapsed();
    Record::Step(Step {
        agent,
        turn: input.turn,
        step: input.step,
        given: input.given,
        events: u32::try_from(input.events.len()).unwrap(),
        ran: Micros(100),
        digest: Digest([7; 32]),
        result,
    })
}
