//! Numbers at their ends, from everyone who may choose some: people, agents' code and providers. All
//! machines apply the same record, so none may overflow or fail for them.

use std::num::NonZeroU64;

use colossal_core::testing::{self, Dice, expect_step};
use colossal_core::{
    AgentChange, Attempt, BoundaryChange, CallName, Command, Decision, Effect, Evidence, GatewayId,
    Key, Less, Limits, Millis, Money, NewAgent, NewCall, Part, Price, Record, Row, Seed, Sending,
    Setup, StepResult, Task, Time, Tool, Verdict, Within, limits, next_input, tasks,
};

use crate::by_hand::{one_agent, step_of};
use crate::scripts::{
    HOME, PROGRAM, PROVIDER, ROOM, TOP, done, name, new_agent, provider, setup, to,
};
use crate::world::World;

fn any(dice: &mut Dice) -> u64 {
    let ends = [0, 1, 2, 100, 10_000, u64::MAX / 2, u64::MAX - 1, u64::MAX];
    dice.pick(&ends)
}

fn any_limits(dice: &mut Dice) -> Limits {
    let mut limits = Limits {
        day: Money(any(dice)),
        month: Money(any(dice)),
        all: Money(any(dice)),
        agents: any(dice),
        bytes: any(dice),
        steps: NonZeroU64::new(any(dice)).unwrap_or(NonZeroU64::MIN),
    };
    // Most have to let something happen.
    if dice.roll(4) > 0 {
        (limits.agents, limits.bytes) = (u64::MAX, u64::MAX - dice.roll(2));
    }
    limits
}

fn any_sending(dice: &mut Dice) -> Sending {
    dice.pick(&[Sending::Repeat, Sending::Keyed, Sending::Once])
}

fn any_time(world: &World, dice: &mut Dice) -> Time {
    let soon = world.time.after(Millis(dice.roll(100_000)));
    let far = Time(any(dice));
    dice.pick(&[far, soon, soon])
}

fn any_effect(world: &World, dice: &mut Dice) -> Effect {
    let tag = dice.pick(&["a", "b", "c"]).into();
    match dice.roll(12) {
        0..5 => Effect::Call(NewCall {
            tag,
            tool: None,
            address: "https://provider.test/v1".to_owned(),
            content: b"please".to_vec(),
            less: Less {
                sending: (dice.roll(2) == 0).then(|| any_sending(dice)),
                worst: (dice.roll(2) == 0).then(|| Money(any(dice))),
                room: (dice.roll(2) == 0).then(|| any(dice)),
                deadline: (dice.roll(2) == 0).then(|| any_time(world, dice)),
            },
        }),
        5 => Effect::Timer {
            tag,
            at: any_time(world, dice),
        },
        6 => Effect::Receive {
            tag,
            deadline: any_time(world, dice),
        },
        7 => Effect::Ask {
            tag,
            deadline: any_time(world, dice),
            question: vec![],
            room: any(dice).min(limits::ANSWER),
        },
        8 => Effect::Cut {
            list: "list".into(),
            items: any(dice),
        },
        9 => Effect::Append {
            list: "list".into(),
            item: vec![1; 3],
        },
        10 => Effect::MakeBoundary {
            name: tag,
            within: Within::Itself,
            limits: any_limits(dice),
        },
        _ => Effect::Cancel { tag },
    }
}

fn any_evidence(is_wild: bool, dice: &mut Dice) -> Evidence {
    let cost = Money(any(dice)).min(if is_wild { Money::MAX } else { Money::ZERO });
    match dice.roll(6) {
        0 | 1 => Evidence::Answered {
            answer: b"yes".to_vec(),
            cost,
        },
        2 | 3 => Evidence::Failed {
            cost,
            pause: Millis(any(dice)),
        },
        4 => Evidence::NotDone { cost },
        _ => Evidence::Lost,
    }
}

fn any_tool(dice: &mut Dice) -> Tool {
    let cost = Money(any(dice));
    let name = "prices".into();
    Tool {
        sending: any_sending(dice),
        price: match dice.roll(2) {
            0 => Price::Fixed(cost),
            _ => Price::List { name, worst: cost },
        },
        room: any(dice).min(limits::ANSWER),
        patience: Millis(any(dice)),
        ask_first: dice.roll(4) == 0,
        ..provider()
    }
}

/// What the leader would do with one of its tasks.
fn work_on(world: &World, task: &Task, is_wild: bool, dice: &mut Dice) -> Option<Record> {
    let settle = |attempt, dice: &mut Dice| Record::Settle {
        attempt,
        evidence: any_evidence(is_wild, dice),
    };
    match *task {
        Task::Step(agent) => {
            let next = next_input(&world.state, agent, world.time, Seed([0; 32]));
            let effects = (0..dice.roll(4)).map(|_| any_effect(world, dice)).collect();
            let result = match dice.roll(2) {
                0 => StepResult::Open(effects),
                _ => done(effects),
            };
            Some(Record::Step(step_of(expect_step(next), result)))
        }
        Task::Claim(attempt) => Some(Record::Claim {
            attempt,
            gateway: GatewayId(1),
        }),
        Task::Send(attempt) | Task::Stop(attempt) => Some(settle(attempt, dice)),
        Task::Wake(..) => None,
    }
}

fn from_outside(world: &World, is_wild: bool, dice: &mut Dice) -> Command {
    let boundary = dice.pick(&[TOP, HOME, ROOM]);
    let agent = dice.pick(&world.living());
    match dice.roll(8) {
        0 => Command::PutTool {
            boundary,
            name: PROVIDER.into(),
            tool: any_tool(dice),
        },
        1 if is_wild => Command::Boundary {
            id: boundary,
            change: BoundaryChange::Limit(any_limits(dice)),
        },
        2 if is_wild => Command::Agent {
            agent,
            change: AgentChange::Limit(any_limits(dice)),
        },
        1 | 2 => Command::MakeBoundary {
            parent: boundary,
            name: name(dice.roll(3)),
            limits: any_limits(dice),
        },
        3 => Command::MakeAgent {
            boundary: HOME,
            new: NewAgent {
                setup: Setup {
                    limits: any_limits(dice),
                    ..setup(PROGRAM)
                },
                ..new_agent(2 + dice.roll(3), "hello")
            },
        },
        4 => decide(world, is_wild, dice).unwrap_or_else(|| to(HOME, 1, vec![])),
        5 => Command::Agent {
            agent,
            change: AgentChange::Resume,
        },
        _ => to(HOME, 1, b"go on".to_vec()),
    }
}

/// Agrees to a call for some time, or says what became of one of which nobody knows.
fn decide(world: &World, is_wild: bool, dice: &mut Dice) -> Option<Command> {
    let calls: Vec<_> = world.state.iter().filter_map(called).collect();
    let (call, number, worst) = *calls.get(usize::try_from(dice.roll(4)).unwrap())?;
    if dice.roll(2) == 0 {
        return Some(Command::Settle {
            attempt: Attempt { call, number },
            evidence: any_evidence(is_wild, dice),
        });
    }
    let request = Key::Agent(call.agent, Part::Request(call.effect));
    let Some(Row::Request(request)) = world.state.get(&request) else {
        return None;
    };
    Some(Command::Decide(Decision {
        call,
        digest: request.digest(worst),
        verdict: Verdict::Yes {
            lasts: Millis(any(dice)),
        },
    }))
}

fn called((key, row): (&Key, &Row)) -> Option<(CallName, u32, Money)> {
    match (key, row) {
        (Key::Agent(agent, Part::Call(effect)), Row::Call(call)) => {
            let (agent, effect) = (*agent, *effect);
            Some((CallName { agent, effect }, call.attempt, call.terms.worst))
        }
        _ => None,
    }
}

#[test]
fn numbers_at_their_ends_stop_nobody() {
    let mut accepted = 0;
    for seed in 0..60 {
        println!("seed {seed}");
        let mut dice = Dice(seed);
        // A provider that charges more than it may, or a limit below what is in use, takes someone over
        // a limit. That is no error, but fails the check.
        let is_wild = seed % 2 == 1;
        let mut world = one_agent(Limits {
            agents: u64::MAX,
            bytes: u64::MAX,
            ..any_limits(&mut dice)
        });
        for _ in 0..300 {
            let tasks: Vec<_> = tasks(&world.state).map(Result::unwrap).collect();
            let record = match dice.roll(10) {
                0..3 => world.commanded(from_outside(&world, is_wild, &mut dice)),
                3..5 => {
                    world.time = world.time.after(Millis(dice.pick(&[1, 1_000, 90_000_000])));
                    Record::Tick
                }
                _ if tasks.is_empty() => Record::Tick,
                _ => {
                    let index = dice.roll(u64::try_from(tasks.len()).unwrap());
                    let task = &tasks[usize::try_from(index).unwrap()];
                    work_on(&world, task, is_wild, &mut dice).unwrap_or(Record::Tick)
                }
            };
            accepted += u32::from(world.try_unchecked(record).is_ok());
            if !is_wild {
                testing::check(&world.state);
            }
        }
    }
    assert!(accepted > 8_000, "{accepted}");
}
