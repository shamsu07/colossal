//! How long the rules take, on rows in memory and without the checks of the bench.

use std::time::{Duration, Instant};

use colossal_core::{
    AgentId, AgentRef, Attempt, BoundaryId, CallName, CodeVersion, Command, Effect, EffectId,
    Entry, Evidence, Input, Limits, Millis, Money, NewAgent, Record, RecordNumber, Seed, Sending,
    StepNumber, StepResult, Terms, Time, TurnNumber, next_run,
};

use crate::by_hand::step_of;
use crate::scripts::{HOME, ROOM, TOP, done, request};
use crate::state::{State, apply};
use crate::world::World;

const KB: usize = 1 << 10;

/// Rows and a clock, without a leader, a provider or any checks.
struct Bare {
    state: State,
    number: u64,
    time: Time,
}

impl Bare {
    fn apply(&mut self, record: Record) -> Duration {
        self.number += 1;
        let entry = Entry {
            number: RecordNumber(self.number),
            time: self.time,
            record,
        };
        let start = Instant::now();
        apply(&mut self.state, entry).unwrap();
        start.elapsed()
    }

    fn input(&self, agent: AgentRef) -> (Input, Duration) {
        let start = Instant::now();
        let run = next_run(&self.state, agent, self.time, Seed([0; 32]));
        let took = start.elapsed();
        (run.unwrap().unwrap().next, took)
    }
}

fn set(name: u64) -> Effect {
    Effect::Set {
        name: name.to_string().as_str().into(),
        value: vec![b'v'; KB],
    }
}

fn append() -> Effect {
    Effect::Append {
        list: "talk".into(),
        item: vec![b'i'; KB],
    }
}

fn call(now: Time) -> Effect {
    Effect::Call {
        tag: "model".into(),
        deadline: now.after(Millis(600_000)),
        request: vec![b'r'; 10 * KB],
        terms: Terms {
            sending: Sending::Repeat,
            worst: Money(5),
            room: 8 * 1_024,
        },
    }
}

/// Every agent has a turn of two steps with a model call between them, and 20 values.
fn measure(agents: u64) {
    let world = World::new(|_| done(vec![]));
    let mut bare = Bare {
        state: State::new(),
        number: 0,
        time: world.time,
    };
    for (id, parent) in [(TOP, None), (HOME, Some(TOP)), (ROOM, Some(HOME))] {
        let limits = Limits::NONE;
        let command = Command::MakeBoundary { id, parent, limits };
        let request = request(&world, 1_000_000 + id.0);
        bare.apply(Record::Outside { request, command });
    }
    let names = [
        "make",
        "input",
        "first step",
        "answer",
        "input",
        "last step",
    ];
    let mut times = names.map(|name| (name, Vec::new()));
    for id in 0..agents {
        let agent = make(&mut bare, &world, id, ROOM, &mut times[0].1);
        let (input, took) = bare.input(agent);
        times[1].1.push(took);
        let mut effects: Vec<Effect> = (0..20).map(set).collect();
        effects.extend([append(), call(bare.time)]);
        let step = step_of(input, StepResult::Open(effects));
        times[2].1.push(bare.apply(Record::Step(step)));

        let effect = EffectId {
            turn: TurnNumber(1),
            step: StepNumber(1),
            place: 21,
        };
        let attempt = Attempt {
            call: CallName { agent, effect },
            number: 1,
        };
        let evidence = Evidence::Answered {
            answer: vec![b'a'; 4 * KB],
            cost: Money(3),
        };
        times[3]
            .1
            .push(bare.apply(Record::Settle { attempt, evidence }));
        let (input, took) = bare.input(agent);
        times[4].1.push(took);
        let step = step_of(input, done(vec![set(0), append()]));
        times[5].1.push(bare.apply(Record::Step(step)));
    }
    println!("{agents} agents, {} rows", bare.state.len());
    for (name, mut times) in times {
        times.sort_unstable();
        let (median, slow) = (times[times.len() / 2], times[times.len() * 99 / 100]);
        println!("  {name}: {median:?}, 99% within {slow:?}");
    }
}

fn make(
    bare: &mut Bare,
    world: &World,
    id: u64,
    boundary: BoundaryId,
    times: &mut Vec<Duration>,
) -> AgentRef {
    let new = NewAgent {
        id: AgentId(id.into()),
        boundary,
        code: CodeVersion(1),
        text: vec![b't'; KB],
    };
    let birth = RecordNumber(bare.number + 1);
    let request = request(world, id);
    let command = Command::MakeAgent(new);
    times.push(bare.apply(Record::Outside { request, command }));
    AgentRef {
        id: AgentId(id.into()),
        birth,
    }
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn cost_of_the_rules() {
    measure(1_000);
    measure(20_000);
}
