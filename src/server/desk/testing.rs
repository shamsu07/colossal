//! A store on disk with agents in it, for reading.

use std::path::Path;

use colossal_core::testing::expect_step;
use colossal_core::testing::scripts::{SECRET, groundwork, make, name};
use colossal_core::{
    AgentRef, BoundaryId, Caller, Command, Digest, Effect, Entry, Limits, Micros, Name, Record,
    RecordNumber, Request, RequestId, Rows, Seed, Step, StepResult, Time, find_agent, next_input,
};
use colossal_door::Signature;
use colossal_store::{Log, Memory, Store};

use super::visitor::Visitor;

pub(super) const NOW: Time = Time(1_798_329_540_000);

/// What a node with 8 GB could give.
const MEMORY: Memory = Memory {
    changes: 1 << 30,
    cache: 1 << 30,
};

pub(super) struct World {
    pub(super) store: Store,
    /// The number of the last record.
    pub(super) last: u64,
}

impl World {
    /// `last` is the last record of the log, if there is one.
    pub(super) fn open(directory: &Path, last: u64) -> Self {
        let log = Log {
            id: 1,
            trimmed: RecordNumber(0),
            last: RecordNumber(last),
        };
        let store = Store::open(directory, log, MEMORY).unwrap();
        Self { store, last }
    }

    /// With the first person, and boundaries two deep.
    pub(super) fn new(directory: &Path) -> Self {
        let mut world = Self::open(directory, 0);
        for command in groundwork(Limits::NONE) {
            world.outside(command);
        }
        world
    }

    pub(super) fn rows(&self) -> &dyn Rows {
        self.store.rows()
    }

    /// The first person, who may do everything.
    pub(super) fn visitor(&self) -> Visitor {
        let signature = Signature {
            caller: Caller::FIRST,
            hash: Digest::of(SECRET.as_bytes()),
        };
        Visitor::meet(self.rows(), signature, NOW).unwrap()
    }

    /// The first person's request for this.
    pub(super) fn request(&self) -> Request {
        Request {
            caller: Caller::FIRST,
            id: RequestId {
                made: NOW,
                nonce: self.last,
            },
            digest: Digest([7; 32]),
        }
    }

    pub(super) fn outside(&mut self, command: Command) {
        let request = self.request();
        self.accept(Record::Outside { request, command });
    }

    pub(super) fn agent(&mut self, number: u64, boundary: BoundaryId) -> AgentRef {
        self.outside(make(number, boundary, "wake up"));
        let agent = find_agent(self.rows(), boundary, &name(number));
        agent.unwrap().unwrap()
    }

    /// Its next step comes to this.
    pub(super) fn step(&mut self, agent: AgentRef, result: StepResult) {
        let input = next_input(self.rows(), agent, NOW, Seed([7; 32]));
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

    fn accept(&mut self, record: Record) {
        self.last += 1;
        let entry = Entry {
            number: RecordNumber(self.last),
            time: NOW,
            record,
        };
        self.store.apply(entry).unwrap();
    }
}

/// So many questions of so many bytes to a person.
pub(super) fn asks(count: usize, bytes: usize) -> StepResult {
    let ask = |number: usize| Effect::Ask {
        tag: Name(number.to_string()),
        deadline: Time(NOW.0 + 60_000),
        question: format!("{:?}", "q".repeat(bytes)).into_bytes(),
        room: 1_000,
    };
    StepResult::Open((0..count).map(ask).collect())
}
