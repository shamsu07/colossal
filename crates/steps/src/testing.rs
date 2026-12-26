//! A leader without a log or gateways, for tests: every record is saved at once, and time passes
//! only when nothing else is left to do. The rules of the core are checked after each record.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::mem;

use colossal_core::testing::{Dice, State, check};
use colossal_core::{
    AgentRef, Attempt, BoundaryId, Caller, Command, Digest, Entry, Error, Evidence, GatewayId,
    HashKey, Key, Limits, Name, NewAgent, Next, Part, Record, RecordNumber, Refusal, Request,
    RequestId, Run, Seed, Setup, Task, Time, Tool, ToolRequest, apply, find_agent, next_run,
    next_wake,
};

/// Where the agents live, inside of an outermost boundary.
pub const HOME: BoundaryId = BoundaryId::made_by(RecordNumber(2), 0);

#[derive(Debug)]
pub struct World {
    pub state: State,
    pub time: Time,
    records: u64,
    dice: Dice,
    calls: Vec<(Attempt, ToolRequest)>,
    /// What the gateway will learn of calls that are out, and when.
    flights: Vec<(Time, Attempt, Evidence)>,
}

impl World {
    /// The limits are those of [`HOME`].
    pub fn new(seed: u64, limits: Limits) -> Self {
        let mut world = Self {
            state: State::new(),
            time: Time(1_798_329_540_000),
            records: 0,
            dice: Dice(seed),
            calls: Vec::new(),
            flights: Vec::new(),
        };
        let begin = Command::Begin {
            hash_key: HashKey([7; 32]),
            limits: Limits::NONE,
            name: "first".into(),
            key: Digest([0; 32]),
        };
        let make_home = Command::MakeBoundary {
            parent: BoundaryId::OUTERMOST,
            name: "home".into(),
            limits,
        };
        for command in [begin, make_home] {
            world.command(command).unwrap();
        }
        world
    }

    pub fn command(&mut self, command: Command) -> Result<RecordNumber, Refusal> {
        let request = Request {
            caller: Caller::FIRST,
            id: RequestId {
                made: self.time,
                nonce: self.records,
            },
            digest: Digest([0; 32]),
        };
        self.save(Record::Outside { request, command })
    }

    pub fn put_tool(&mut self, name: &str, tool: Tool) {
        let name = name.into();
        let boundary = HOME;
        let put = Command::PutTool {
            boundary,
            name,
            tool,
        };
        self.command(put).unwrap();
    }

    /// Adds a program of its own name. `start` is what its start has to be like.
    pub fn add_program(&mut self, start: Digest, text: &str) -> Name {
        let name = Name(format!("program {}", self.records));
        let put = Command::PutProgram {
            boundary: HOME,
            name: name.clone(),
            start,
            text: text.into(),
        };
        self.command(put).unwrap();
        name
    }

    pub fn make_agent(&mut self, name: &str, program: &Name, text: &str) -> AgentRef {
        let name = Name::from(name);
        let setup = Setup {
            program: program.clone(),
            limits: Limits::NONE,
        };
        let new = NewAgent {
            name: name.clone(),
            setup,
            text: text.into(),
        };
        let boundary = HOME;
        self.command(Command::MakeAgent { boundary, new }).unwrap();
        find_agent(&self.state, HOME, &name).unwrap().unwrap()
    }

    /// Saves a record, and does at once what a leader then does.
    pub fn save(&mut self, record: Record) -> Result<RecordNumber, Refusal> {
        let number = RecordNumber(self.records + 1);
        let entry = Entry {
            number,
            time: self.time,
            record,
        };
        let applied = match apply(&mut self.state, entry) {
            Ok(applied) => applied,
            Err(Error::Refused(refusal)) => return Err(refusal),
            Err(Error::Rows(error)) => panic!("{error}"),
        };
        self.records += 1;
        check(&self.state);
        for task in applied.tasks {
            self.take(&task);
        }
        Ok(number)
    }

    fn take(&mut self, task: &Task) {
        match *task {
            Task::Claim(attempt) => {
                let gateway = GatewayId(1);
                self.save(Record::Claim { attempt, gateway }).unwrap();
            }
            Task::Send(attempt) => {
                let request = Part::Request(attempt.call.effect);
                let request = &self.state[&Key::Agent(attempt.call.agent, request)];
                let request = ToolRequest::try_from(request.clone()).unwrap();
                self.calls.push((attempt, request));
            }
            // Its answer comes all the same.
            Task::Stop(_) | Task::Step(_) | Task::Wake(..) => {}
        }
    }

    /// What it takes to run the agent's next step, if it has one.
    pub fn next_run(&mut self, agent: AgentRef) -> Option<Run> {
        let seed = Seed([0; 32].map(|_| u8::try_from(self.dice.roll(256)).unwrap()));
        match next_run(&self.state, agent, self.time, seed).unwrap() {
            Next::Nothing => None,
            Next::Step(run) => Some(run),
            Next::Outdated(..) => panic!("each program has one version"),
        }
    }

    /// The calls that went out since the last time.
    pub fn take_calls(&mut self) -> Vec<(Attempt, ToolRequest)> {
        mem::take(&mut self.calls)
    }

    /// The gateway will learn this of the attempt after so many milliseconds.
    pub fn answer(&mut self, attempt: Attempt, millis: u64, evidence: Evidence) {
        let at = Time(self.time.0 + millis);
        self.flights.push((at, attempt, evidence));
    }

    /// Lets time pass until something happens. False if nothing ever will.
    pub fn wait(&mut self) -> bool {
        let first = (0..self.flights.len()).min_by_key(|place| self.flights[*place].0);
        let arrival = first.map(|place| self.flights[place].0);
        let wake = next_wake(&self.state).unwrap();
        let Some(next) = arrival.into_iter().chain(wake).min() else {
            return false;
        };
        self.time = self.time.max(next);
        let record = match first {
            Some(place) if arrival == Some(next) => {
                let (_, attempt, evidence) = self.flights.remove(place);
                Record::Settle { attempt, evidence }
            }
            Some(_) | None => Record::Tick,
        };
        // Refused if the agent is gone, for example.
        let _ = self.save(record);
        true
    }
}
