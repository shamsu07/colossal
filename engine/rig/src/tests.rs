//! The adapter's tests, which run in the engine as an agent, and proof that the rig sees a difference
//! when there is one. They need what `build.sh` and `build.js` make.

use std::collections::BTreeMap;
use std::fs;

use serde_json::json;

use crate::program::{self, Engine, Start, State};
use crate::protocol::{Event, Status};
use crate::services::{Plan, Services};
use crate::turn::{self, Difference, Saved, Turn, Waiting};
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
    let start = engine
        .start(&save(&engine, "adapter-tests").unwrap())
        .unwrap();
    let state = State {
        values: BTreeMap::from([("large".into(), r#"["é"]"#.into())]),
        lists: BTreeMap::from([("talk".into(), vec!["1".into(), "2".into(), "3".into()])]),
    };
    let message = Event::Message {
        body: json!(null),
        values: BTreeMap::from([("small".into(), json!({"a": 1}))]),
        lists: BTreeMap::from([("talk".into(), 3)]),
    };
    let run = |waiting| {
        let mut world = World::new(1, Services::new(Plan { open: 0, calls: 0 }));
        let message = message.clone();
        turn::run(&engine, &start, &state, message, &mut world, waiting).unwrap()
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

/// A turn of an agent with 20 calls open at once.
fn turn(engine: &Engine) -> (Start, Turn) {
    let start = engine.start(&save(engine, "ai-sdk").unwrap()).unwrap();
    let plan = Plan {
        open: 20,
        calls: 40,
    };
    let message = Event::Message {
        body: json!({"question": "why?", "stream": false}),
        values: BTreeMap::new(),
        lists: BTreeMap::new(),
    };
    let mut world = World::new(3, Services::new(plan));
    let state = State::default();
    let waiting = Waiting::InMemory;
    let turn = turn::run(engine, &start, &state, message, &mut world, waiting).unwrap();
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
