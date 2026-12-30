//! The adapter's tests, which run in the engine as an agent, and proof that the rig sees a difference
//! when there is one. They need what `build.sh` and `build.js` make.

use std::collections::BTreeMap;
use std::fs;

use colossal_core::Name;
use colossal_worker::{Tag, Wait};
use serde_json::{Value, json};

use crate::program::{self, Engine, Start, State};
use crate::protocol::{Answer, Beginning, Effect, Event, Outcome, Status};
use crate::services::{Plan, Services};
use crate::trial;
use crate::turn::{self, Difference, Origin, Saved, Turn, Waiting};
use crate::world::World;
use crate::{built, save};

fn engine() -> Engine {
    Engine::new(&fs::read(built("engine.wasm")).unwrap()).unwrap()
}

#[test]
fn the_adapter_passes_its_own_tests_and_runs_again_exactly() {
    let tests = program::thread().spawn(adapter_tests).unwrap();
    tests.join().unwrap();
}

fn adapter_tests() {
    let engine = engine();
    let start = Start::new(&save(&engine, "adapter-tests").unwrap()).unwrap();
    let state = State {
        values: BTreeMap::from([("large".into(), r#"["é"]"#.into())]),
        lists: BTreeMap::from([
            ("talk".into(), vec!["1".into(), "2".into(), "3".into()]),
            ("untold".into(), vec!["7".into()]),
        ]),
    };
    let told = Beginning {
        number: 5,
        values: BTreeMap::from([("small".into(), json!({"a": 1}))]),
        lists: BTreeMap::from([("talk".into(), 3)]),
        complete: false,
        waits: [],
    };
    let origin = Origin {
        engine: &engine,
        start: &start,
        state: &state,
        told: &told,
    };
    let run = |waiting| {
        let mut world = World::new(1, Services::new(Plan { open: 0, calls: 0 }));
        turn::run(origin, message(json!(null)), &mut world, waiting).unwrap()
    };
    let kept = run(Waiting::InMemory);
    let Status::Done { result } = &kept.status else {
        panic!("{:?}", kept.status);
    };
    let result = result.as_ref().unwrap();
    assert_eq!(result["failed"], json!([]));
    assert!(result["passed"].as_u64().unwrap() > 30, "{result}");
    assert!(turn::compare(&kept, &run(Waiting::ThrownAway)).is_none());
}

fn message(body: Value) -> Event {
    let from = json!({"caller": "7"});
    Event::Message { from, body }
}

/// A turn of an agent with 20 calls open at once.
fn turn(engine: &Engine) -> (Start, Turn) {
    let start = Start::new(&save(engine, "ai-sdk").unwrap()).unwrap();
    let plan = Plan {
        open: 20,
        calls: 40,
    };
    let message = message(json!({"question": "why?", "stream": false}));
    let mut world = World::new(3, Services::new(plan));
    let origin = Origin {
        engine,
        start: &start,
        state: &State::default(),
        told: &Beginning::default(),
    };
    let waiting = Waiting::InMemory;
    let turn = turn::run(origin, message, &mut world, waiting).unwrap();
    assert!(turn.most_open >= 20);
    (start, turn)
}

/// What the rig says when the turn runs again after this change to what was saved.
fn difference(change: impl Fn(&mut Vec<Saved>)) -> Option<Difference> {
    let engine = engine();
    let (start, turn) = turn(&engine);
    let mut saved = turn.saved;
    change(&mut saved);
    let mut program = engine.run(&start, State::default()).unwrap();
    turn::run_again(&mut program, &saved).unwrap()
}

#[test]
fn a_turn_runs_again_exactly_from_what_was_saved() {
    assert_eq!(difference(|_| {}), None);
}

#[test]
fn answers_in_the_order_of_their_calls_are_noticed() {
    let changed = difference(|saved| {
        let tag = |saved: &Saved| {
            let (_, rest) = saved.input.event.split_once(r#""tag":"#)?;
            rest.split(',').next()?.parse::<u64>().ok()
        };
        let mut inputs: Vec<_> = saved
            .iter()
            .map(|saved| (tag(saved), saved.input.clone()))
            .collect();
        // The first event is the message, and the timers stay where they are.
        let answers: Vec<_> = (0..inputs.len())
            .filter(|index| inputs[*index].0.is_some())
            .collect();
        let mut sorted: Vec<_> = answers.iter().map(|index| inputs[*index].clone()).collect();
        sorted.sort_by_key(|(tag, _)| *tag);
        for (index, input) in answers.into_iter().zip(sorted) {
            inputs[index] = input;
        }
        for (saved, (_, input)) in saved.iter_mut().zip(inputs) {
            saved.input = input;
        }
    });
    assert!(changed.is_some());
}

#[test]
fn another_time_is_noticed() {
    let changed = difference(|saved| saved.iter_mut().for_each(|saved| saved.input.time += 1));
    assert!(changed.is_some());
}

#[test]
fn another_seed_is_noticed() {
    let changed = difference(|saved| saved.iter_mut().for_each(|saved| saved.input.seed += 1));
    assert!(changed.is_some());
}

#[test]
fn another_answer_is_noticed() {
    let changed = difference(|saved| {
        let input = &mut saved[1].input;
        input.event = input.event.replacen("toolu_", "toolu_x", 1);
    });
    assert!(changed.is_some());
}

#[test]
fn two_runs_of_a_turn_differ_in_an_outcome_a_log_a_step_or_the_memory() {
    let turn = turn_of("async () => (await fetch('https://echo.example/')).status");
    let compare = |change: fn(&mut Turn)| {
        let mut other = turn.clone();
        change(&mut other);
        turn::compare(&turn, &other).map(|difference| difference.step)
    };
    assert_eq!(compare(|_| {}), None);
    assert_eq!(
        compare(|turn| turn.saved[1].output.outcome.push(' ')),
        Some(1)
    );
    assert_eq!(
        compare(|turn| turn.saved[0].output.log.push("more".into())),
        Some(0)
    );
    assert_eq!(compare(|turn| turn.saved.truncate(1)), Some(1));
    assert_eq!(compare(|turn| turn.memory[0] ^= 1), Some(2));
}

/// The turn of a small program.
fn turn_of(program: &str) -> Turn {
    let mut world = World::new(1, Services::new(Plan { open: 0, calls: 0 }));
    turn_from(program, message(json!(null)), &mut world)
}

/// `program` is what it calls `agent` with.
fn turn_from(program: &str, event: Event, world: &mut World) -> Turn {
    let engine = engine();
    let adapter = fs::read_to_string(built("adapter.js")).unwrap();
    let script = format!("process.getBuiltinModule('colossal').agent({program})");
    let start = Start::new(&engine.save(&[&adapter, &script]).unwrap()).unwrap();
    let origin = Origin {
        engine: &engine,
        start: &start,
        state: &State::default(),
        told: &Beginning::default(),
    };
    turn::run(origin, event, world, Waiting::ThrownAway).unwrap()
}

fn assert_fails(program: &str, expected: &str) {
    let Status::Failed { reason } = turn_of(program).status else {
        panic!("{program} doesn't fail");
    };
    assert!(reason.starts_with(expected), "{reason}");
}

#[test]
fn a_rejection_that_nobody_handles_ends_the_turn() {
    let sleeps = "await new Promise((resolve) => setTimeout(resolve, 5));";
    let lost = format!("async () => {{ Promise.reject(new Error('lost')); {sleeps} }}");
    assert_fails(&lost, "Error: lost");
    let handled = format!("async () => {{ Promise.reject(1).catch(() => 2); {sleeps} return 3; }}");
    let Status::Done { result } = turn_of(&handled).status else {
        panic!("a handled rejection ended the turn");
    };
    assert_eq!(result, Some(json!(3)));
}

#[test]
fn the_log_shows_values_as_text() {
    let turn = turn_of("() => console.log('a', { b: [1] }, undefined, new Error('c'))");
    let line = &turn.saved[0].output.log[0];
    assert!(
        line.starts_with(r#"a {"b":[1]} undefined Error: c"#),
        "{line}"
    );
}

#[test]
fn an_error_says_where_in_the_program_it_was_and_where_in_the_adapter() {
    let turn = turn_of("() => {\n  new Headers({ get a() { throw new Error('here'); } });\n}");
    let Status::Failed { reason } = turn.status else {
        panic!("{:?}", turn.status);
    };
    assert!(reason.contains("(agent.js:2:"), "{reason}");
    assert!(reason.contains("(adapter.js:"), "{reason}");
}

#[test]
fn a_program_that_waits_for_nothing_fails() {
    assert_fails(
        "() => new Promise(() => {})",
        "the program waits, but for nothing",
    );
}

#[test]
fn the_host_hears_once_of_a_timer_and_of_a_call_that_is_no_longer_wanted() {
    let turn = turn_of(
        "async () => {
            await new Promise((resolve) => setTimeout(resolve, 5));
            await fetch('https://echo.example/');
            setTimeout(() => {}, 1e6);
            const controller = new AbortController();
            const get = () => fetch('https://echo.example/', { signal: controller.signal });
            await get();
            const late = get().catch(({ name }) => name);
            await Promise.resolve().then(() => controller.abort());
            await fetch('https://echo.example/');
            return late;
        }",
    );
    let effects = turn.saved.iter().flat_map(|saved| {
        let outcome: Outcome = serde_json::from_str(&saved.output.outcome).unwrap();
        outcome.effects
    });
    let effects: Vec<_> = effects
        .filter_map(|effect| match effect {
            Effect::Timer { .. } => Some("timer".to_owned()),
            Effect::Cancel(wait) => Some(format!("cancel {}", Name::from(&wait).0)),
            _ => None,
        })
        .collect();
    let cancels = [r#"cancel {"call":5}"#, r#"cancel {"timer":4}"#];
    assert_eq!(effects, [&["timer", "timer"], &cancels[..]].concat());
}

#[test]
fn what_has_no_name_ends_with_the_turn() {
    let turn = turn_of(
        "() => {
            fetch('https://echo.example/', { colossal: { name: 'model', sending: 'once' } });
            fetch('https://echo.example/').catch(() => {});
        }",
    );
    let outcome: Outcome = serde_json::from_str(&turn.saved[0].output.outcome).unwrap();
    let [Effect::Call(named), Effect::Call(_), Effect::Cancel(wait)] = &outcome.effects[..] else {
        panic!("{outcome:?}");
    };
    assert_eq!(named.tag, Tag::Name("model".into()));
    assert_eq!(*wait, Wait::Call(Tag::Number(1)));
}

#[test]
fn the_signal_aborts_what_waits_once_half_of_the_turns_time_is_spent() {
    // Each step takes a two-hundredth of the time, and the first event comes before any.
    let turn = turn_of(
        "async (_, { limits }) => {
            const { signal } = limits;
            for (let calls = 0; ; calls += 1) {
                try {
                    await fetch('https://echo.example/', { signal });
                } catch ({ name }) {
                    return [name, calls, limits.left().time];
                }
            }
        }",
    );
    let Status::Done { result } = turn.status else {
        panic!("{:?}", turn.status);
    };
    // The answer that came with the hundredth step still counts.
    assert_eq!(result, Some(json!(["TimeoutError", 100, 500_000])));
}

#[test]
fn a_turn_can_begin_with_the_end_of_an_earlier_wait() {
    const PROGRAM: &str = "() => 'a message', ({ timer, message }) => timer?.tag ?? message.failed";
    let begin = |event| {
        let mut world = World::new(1, Services::new(Plan { open: 0, calls: 0 }));
        match turn_from(PROGRAM, event, &mut world).status {
            Status::Done { result } => result,
            other => panic!("{other:?}"),
        }
    };
    let timer = |tag| Event::end(Wait::Timer(tag), Answer::Rang {});
    assert_eq!(begin(timer(Tag::Name("nap".into()))), Some(json!("nap")));
    // The program that waited for it is gone.
    assert_eq!(begin(timer(Tag::Number(1))), None);
}

#[test]
fn what_the_kernel_could_not_read_fails_the_turn() {
    assert_fails(
        "() => { const all = {}; all.all = all; return all; }",
        "TypeError",
    );
    assert_fails("() => { throw '\\ud83d' }", "\u{fffd}");
    assert_fails(
        "() => { const all = new Error('round'); all.cause = all; throw all; }",
        "the program threw something that can't be told",
    );
    let deep = [vec!["["; 100_000], vec!["]"; 100_000]].concat().concat();
    let program = format!("() => JSON.parse('{deep}')");
    let deep = program::thread().spawn(move || assert_fails(&program, "RangeError"));
    deep.unwrap().join().unwrap();
}

#[test]
fn a_changed_limit_is_noticed_where_the_program_looked_and_only_there() {
    let engine = engine();
    let start = Start::new(&save(&engine, "budget").unwrap()).unwrap();
    let plan = Plan { open: 2, calls: 10 };
    let tally = trial::run(&engine, &start, plan, 6, 2);
    assert!(tally.differences.is_empty(), "{:?}", tally.differences);
    assert!((1..6).contains(&tally.limits_noticed));
}
