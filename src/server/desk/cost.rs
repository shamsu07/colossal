//! What it costs the server's loop to read for people.
//!
//! `cargo test --release --lib server::desk::cost -- --ignored --nocapture`

use std::path;
use std::time::Instant;

use colossal_core::testing::expect_step;
use colossal_core::testing::scripts::{HOME, ROOM, done, groundwork, make, name};
use colossal_core::{
    AgentRef, Command, Digest, Effect, Entry, Limits, Micros, Name, Record, RecordNumber, Request,
    Seed, Step, StepResult, Time, find_agent, next_input,
};
use colossal_door::{Page, Path, Question};
use colossal_store::{Log, Memory, Store};

use super::visitor::Visitor;
use super::*;

/// What a node with 8 GB could give.
const MEMORY: Memory = Memory {
    changes: 1 << 30,
    cache: 1 << 30,
};
const NOW: Time = Time(1_798_329_540_000);
const AGENTS: u64 = 50_000;

struct Bench {
    store: Store,
    last: u64,
}

fn open(directory: &path::Path, last: u64) -> Bench {
    let log = Log {
        id: 1,
        trimmed: RecordNumber(0),
        last: RecordNumber(last),
    };
    let store = Store::open(directory, log, MEMORY).unwrap();
    Bench { store, last }
}

impl Bench {
    fn accept(&mut self, record: Record) {
        self.last += 1;
        let number = RecordNumber(self.last);
        let time = NOW;
        let entry = Entry {
            number,
            time,
            record,
        };
        self.store.apply(entry).unwrap();
    }

    fn outside(&mut self, command: Command) {
        let request = Request {
            caller: Caller::FIRST,
            id: RequestId {
                made: NOW,
                nonce: self.last,
            },
            digest: Digest([7; 32]),
        };
        self.accept(Record::Outside { request, command });
    }

    fn agent(&mut self, number: u64, boundary: colossal_core::BoundaryId) -> AgentRef {
        self.outside(make(number, boundary, "wake up"));
        let agent = find_agent(self.store.rows(), boundary, &name(number));
        agent.unwrap().unwrap()
    }

    fn step(&mut self, agent: AgentRef, result: StepResult) {
        let input = next_input(self.store.rows(), agent, NOW, Seed([7; 32]));
        let input = expect_step(input);
        self.accept(Record::Step(Step {
            agent,
            turn: input.turn,
            step: input.step,
            given: input.given,
            events: u32::try_from(input.events.len()).unwrap(),
            ran: Micros(100),
            digest: Digest([7; 32]),
            result,
        }));
    }
}

fn asks(count: usize, bytes: usize) -> StepResult {
    let ask = |number: usize| Effect::Ask {
        tag: Name(number.to_string()),
        deadline: Time(NOW.0 + 60_000),
        question: format!("{:?}", "q".repeat(bytes)).into_bytes(),
        room: 1_000,
    };
    StepResult::Open((0..count).map(ask).collect())
}

/// Many agents that sleep, 500 that ask something, one that asks much, and one with long lists.
fn fill(bench: &mut Bench) {
    for command in groundwork(Limits::NONE) {
        bench.outside(command);
    }
    for number in 0..AGENTS {
        let agent = bench.agent(number, HOME);
        bench.step(agent, done(vec![]));
    }
    for number in 0..500 {
        let agent = bench.agent(number, ROOM);
        bench.step(agent, asks(1, 1_000));
    }
    let agent = bench.agent(500, ROOM);
    bench.step(agent, asks(100, 70_000));
    let agent = bench.agent(501, ROOM);
    let item = |_| Effect::Append {
        list: "list".into(),
        item: vec![b'1'; 1_000],
    };
    bench.step(agent, done((0..900).map(item).collect()));
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn reads_in_the_loop() {
    let directory = tempfile::tempdir().unwrap();
    let mut bench = open(directory.path(), 0);
    fill(&mut bench);
    let written = bench.store.checkpoint().unwrap().unwrap().write().unwrap();
    bench.store.finish(&written).unwrap();
    let last = bench.last;
    drop((bench, written));

    let page = || Page {
        after: None,
        limit: 100,
    };
    let list = |agent: &str| Question::Items {
        agent: agent.into(),
        list: "list".into(),
        from: 0,
        limit: 1_000,
    };
    let questions: [(&str, &str, Question); 7] = [
        ("one agent", "home", Question::Agent("7".into())),
        ("a page of 100 agents", "home", Question::Agents(page())),
        (
            "a stuck page of 500 that sleep",
            "home",
            Question::Stuck(page()),
        ),
        (
            "a stuck page of 100 that ask",
            "home/room",
            Question::Stuck(page()),
        ),
        ("why an agent waits", "home/room", Question::Why("7".into())),
        (
            "an agent that asks 7 MB",
            "home/room",
            Question::Agent("500".into()),
        ),
        ("900 items of 1 KB", "home/room", list("501")),
    ];
    for (what, place, question) in questions {
        // A store that was just opened has nothing in memory.
        let bench = open(directory.path(), last);
        let signature = Signature {
            caller: Caller::FIRST,
            hash: Digest::of(colossal_core::testing::scripts::SECRET.as_bytes()),
        };
        let mut took = Vec::new();
        for _ in 0..20 {
            let (path, question) = (place.parse::<Path>().unwrap(), question.clone());
            let start = Instant::now();
            let visitor = Visitor::meet(bench.store.rows(), signature, NOW).unwrap();
            let answer = questions::answer(bench.store.rows(), &visitor, &path, question);
            took.push(start.elapsed());
            assert!(matches!(answer, Ok(Reaction::Answer(Answer::Found(_)))));
        }
        let first = took[0];
        took.sort();
        println!("{what}: {first:?} at first, then {:?}", took[10]);
    }
}
