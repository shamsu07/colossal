//! How long the rules take, on rows in memory and without the checks of the bench.

use colossal_core::testing::expect_step;
use std::time::{Duration, Instant};

use colossal_core::{
    AgentRef, Attempt, BoundaryChange, BoundaryId, CallName, Caller, Command, Effect, EffectId,
    Entry, Evidence, Input, Less, Limits, Lock, Millis, Money, NewCall, Place, Record,
    RecordNumber, Seed, StepNumber, StepResult, Time, TurnNumber, check_right, find_agent,
    find_tool, limits, next_run, wall_between,
};

use crate::by_hand::{one_agent, step_of};
use crate::scripts::{PROVIDER, ROOM, TOP, done, groundwork, make, name, new_agent, request};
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
        (expect_step(run).next, took)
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
    Effect::Call(NewCall {
        tag: "model".into(),
        tool: None,
        address: "https://provider.test/v1/messages".to_owned(),
        content: vec![b'r'; 10 * KB],
        less: Less {
            worst: Some(Money(5)),
            room: Some(8 * 1_024),
            deadline: Some(now.after(Millis(600_000))),
            ..Less::default()
        },
    })
}

/// The median and nearly the longest of these times.
fn print(name: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let (median, slow) = (times[times.len() / 2], times[times.len() * 99 / 100]);
    println!("  {name}: {median:?}, 99% within {slow:?}");
}

/// Every agent has a turn of two steps with a model call between them, and 20 values.
fn measure(agents: u64) {
    let world = World::new(|_| done(vec![]));
    let mut bare = Bare {
        state: State::new(),
        number: 0,
        time: world.time,
    };
    for (nonce, command) in (1_000_000..).zip(groundwork(Limits::NONE)) {
        let request = request(&world, nonce);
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
        let agent = timed_make(&mut bare, &world, id, ROOM, &mut times[0].1);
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
    for (name, times) in times {
        print(name, times);
    }
}

fn timed_make(
    bare: &mut Bare,
    world: &World,
    id: u64,
    boundary: BoundaryId,
    times: &mut Vec<Duration>,
) -> AgentRef {
    let new = new_agent(id, &"t".repeat(KB));
    let request = request(world, id);
    let command = Command::MakeAgent { boundary, new };
    times.push(bare.apply(Record::Outside { request, command }));
    find_agent(&bare.state, boundary, &name(id))
        .unwrap()
        .unwrap()
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn cost_of_the_rules() {
    measure(1_000);
    measure(20_000);
}

/// Agents 2 and 3 are at the bottom of two branches that are as deep as they may be, with every door
/// between them open and a tool handed down to both. Agent 1 is in `HOME`.
fn deep() -> (World, BoundaryId) {
    let mut world = one_agent(Limits::NONE);
    let mut bottom = TOP;
    for id in [2, 3] {
        bottom = TOP;
        for _ in 2..limits::DEPTH {
            bottom = world.make_boundary(bottom);
            let change = BoundaryChange::Hand(PROVIDER.into());
            world.change_boundary(bottom, change).unwrap();
        }
        world.command(make(id, bottom, "hello")).unwrap();
    }
    let [from, to] = [2, 3].map(|id| world.agent(id));
    while let Some(wall) = wall_between(&world.state, from, to).unwrap() {
        let Place::Boundary(id) = wall.at else {
            panic!("people made them all");
        };
        let (door, lock) = (wall.door, Lock::Open);
        let change = BoundaryChange::Lock { door, lock };
        world.change_boundary(id, change).unwrap();
    }
    (world, bottom)
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn cost_of_the_walls() {
    let (world, bottom) = deep();
    let [from, to] = [2, 3].map(|id| world.agent(id));
    let pause = Command::Boundary {
        id: bottom,
        change: BoundaryChange::Pause,
    };
    let checks: [(&str, &dyn Fn()); 3] = [
        ("may an agent write to another", &|| {
            assert_eq!(wall_between(&world.state, from, to).unwrap(), None);
        }),
        ("may someone pause a boundary", &|| {
            check_right(&world.state, Caller::FIRST, &pause, world.time).unwrap();
        }),
        ("which tool is it", &|| {
            let address = "https://provider.test/v1/messages";
            let found = find_tool(&world.state, from, address, None);
            assert!(found.unwrap().is_ok());
        }),
    ];
    println!("{} deep", limits::DEPTH);
    for (name, check) in checks {
        let times = (0..10_000).map(|_| {
            let start = Instant::now();
            check();
            start.elapsed()
        });
        print(name, times.collect());
    }
    for (name, id) in [("a step at the bottom", 2), ("a step in `HOME`", 1)] {
        let entry = Entry {
            number: RecordNumber(world.records + 1),
            time: world.time,
            record: Record::Step(world.step(id, done(vec![set(0)]))),
        };
        let times = (0..2_000).map(|_| {
            let (mut state, entry) = (world.state.clone(), entry.clone());
            let start = Instant::now();
            apply(&mut state, entry).unwrap();
            start.elapsed()
        });
        print(name, times.collect());
    }
}
