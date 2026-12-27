//! A record takes a bounded time (`colossal_core`, rule 13), also on a state that is on disk, however
//! much was deleted there since the last checkpoint.

use std::time::{Duration, Instant};

use colossal_core::testing::expect_step;
use colossal_core::testing::scripts::{ROOM, done, groundwork, make, name};
use colossal_core::{
    AgentRef, BoundaryChange, Caller, Command, Digest, Entry, Limits, Micros, Millis, Record,
    RecordNumber, Request, RequestId, Seed, Step, StepResult, Time, find_agent, next_input,
    next_wake,
};
use colossal_store::faults::SimulatedDisk;
use colossal_store::{Log, Memory, Store};

struct Machine {
    store: Store,
    number: u64,
    time: Time,
}

impl Machine {
    fn new() -> Self {
        let log = Log {
            id: 7,
            trimmed: RecordNumber(0),
            last: RecordNumber(0),
        };
        let memory = Memory {
            changes: 1 << 30,
            cache: 256 << 20,
        };
        let mut machine = Self {
            store: Store::open_simulated(&SimulatedDisk::default(), log, memory).unwrap(),
            number: 0,
            time: Time(1_798_329_540_000),
        };
        for command in groundwork(Limits::NONE) {
            machine.command(command);
        }
        machine
    }

    fn apply(&mut self, record: Record) -> Duration {
        self.number += 1;
        let entry = Entry {
            number: RecordNumber(self.number),
            time: self.time,
            record,
        };
        let start = Instant::now();
        self.store.apply(entry).unwrap();
        start.elapsed()
    }

    fn command(&mut self, command: Command) {
        let made = self.time;
        let request = Request {
            caller: Caller::FIRST,
            id: RequestId {
                made,
                nonce: self.number,
            },
            digest: Digest([7; 32]),
        };
        self.apply(Record::Outside { request, command });
    }

    fn checkpoint(&mut self) {
        let checkpoint = self.store.checkpoint().unwrap().unwrap();
        self.store.finish(&checkpoint.write().unwrap()).unwrap();
    }

    fn step(&mut self, agent: AgentRef, result: StepResult) {
        let seed = Seed([7; 32]);
        let input = expect_step(next_input(self.store.rows(), agent, self.time, seed));
        let step = Record::Step(Step {
            agent,
            turn: input.turn,
            step: input.step,
            given: input.given,
            events: u32::try_from(input.events.len()).unwrap(),
            ran: Micros(1),
            digest: Digest([7; 32]),
            result,
        });
        self.apply(step);
    }
}

/// How long the ticks take that delete a boundary with so many sleeping agents, for each of them.
fn deletion_of_an_agent_among(agents: u32) -> Duration {
    let mut machine = Machine::new();
    for agent in 0..u64::from(agents) {
        machine.command(make(agent, ROOM, "wake up"));
        let agent = find_agent(machine.store.rows(), ROOM, &name(agent)).unwrap();
        machine.step(agent.unwrap(), done(vec![]));
    }
    // What is left of the requests goes first.
    machine.time = machine.time.after(Millis(2 * 3_600_000));
    while next_wake(machine.store.rows()).unwrap().is_some() {
        machine.apply(Record::Tick);
    }
    machine.checkpoint();
    machine.command(Command::Boundary {
        id: ROOM,
        change: BoundaryChange::Delete,
    });
    let mut all = Duration::ZERO;
    while next_wake(machine.store.rows())
        .unwrap()
        .is_some_and(|time| time <= machine.time)
    {
        all += machine.apply(Record::Tick);
    }
    all / agents
}

#[test]
fn deleting_an_agent_takes_no_longer_the_more_go_with_it() {
    let [few, many] = [1_000, 8_000].map(deletion_of_an_agent_among);
    assert!(many < few * 3, "{few:?} among 1,000, {many:?} among 8,000");
}
