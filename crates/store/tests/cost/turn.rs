//! The one record that costs most: the end of a turn that is as long as the limits allow.

use std::path::Path;
use std::time::{Duration, Instant};

use colossal_core::testing::scripts::done;
use colossal_core::{
    AgentRef, Attempt, CallName, Effect, EffectId, Evidence, Less, Money, NewCall, Record,
    StepNumber, StepResult, Time, TurnNumber, limits,
};

use crate::node::{Node, next_step, step};
use crate::{make_agents, message};

const MB: usize = 1_000_000;

fn set(name: usize, size: usize) -> Effect {
    Effect::Set {
        name: name.to_string().as_str().into(),
        value: vec![b'v'; size],
    }
}

/// Rings at once.
fn timer(node: &Node) -> Effect {
    Effect::Timer {
        tag: "on".into(),
        at: node.time,
    }
}

fn call(node: &Node, tag: usize) -> Effect {
    Effect::Call(NewCall {
        tag: tag.to_string().as_str().into(),
        tool: None,
        address: "https://provider.test/v1/act".to_owned(),
        content: vec![],
        less: Less {
            sending: None,
            worst: Some(Money(1)),
            room: Some(limits::ANSWER),
            deadline: Some(Time(node.time.0 + 60_000)),
        },
    })
}

fn open(node: &mut Node, agent: AgentRef, effects: Vec<Effect>) {
    let record = next_step(node, agent, StepResult::Open(effects));
    node.accept(&record);
    node.accept(&Record::Tick);
}

/// Answers the call that was the `place`th effect of this step, with almost 8 MB.
fn answer(node: &mut Node, agent: AgentRef, turn: u64, step: u32, place: usize) {
    let effect = EffectId {
        turn: TurnNumber(turn),
        step: StepNumber(step),
        place: u16::try_from(place).unwrap(),
    };
    let attempt = Attempt {
        call: CallName { agent, effect },
        number: 1,
    };
    let evidence = Evidence::Answered {
        answer: vec![b'a'; 8 * MB],
        cost: Money(1),
    };
    node.accept(&Record::Settle { attempt, evidence });
}

/// Six answers of 8 MB, each taken in by a step.
fn long_answers(node: &mut Node, agent: AgentRef) {
    let calls = (0..5).map(|tag| call(node, tag)).collect();
    open(node, agent, calls);
    for place in 0..5 {
        answer(node, agent, 2, 1, place);
        let on = timer(node);
        open(node, agent, vec![on]);
    }
}

/// 16 values of 1 MB, each in place of an old one.
fn long_values(node: &mut Node, agent: AgentRef) {
    set_all(node, agent);
    step(node, agent, vec![]);
    message(node, agent, 2);
    set_all(node, agent);
}

fn set_all(node: &mut Node, agent: AgentRef) {
    for values in (0..16).collect::<Vec<_>>().chunks(7) {
        let mut effects: Vec<_> = values.iter().map(|name| set(*name, MB)).collect();
        effects.push(timer(node));
        open(node, agent, effects);
    }
}

/// As many steps as fit into a second of processor time, at 100 µs each.
fn many_steps(node: &mut Node, agent: AgentRef) {
    for _ in 1..9_900 {
        let on = timer(node);
        open(node, agent, vec![on]);
    }
}

/// Eight answers of 8 MB that the turn never took in.
fn many_answers(node: &mut Node, agent: AgentRef) {
    let mut effects = vec![timer(node)];
    effects.extend((0..8).map(|tag| call(node, tag)));
    open(node, agent, effects);
    for place in 1..=8 {
        answer(node, agent, 2, 1, place);
    }
}

/// How long the last record takes, when nothing that it needs is in the store's memory.
fn last_record(directory: &Path, before: fn(&mut Node, AgentRef), result: StepResult) -> Duration {
    let mut node = Node::open(directory, 0);
    let agent = make_agents(&mut node, 1)[0];
    message(&mut node, agent, 1);
    before(&mut node, agent);
    node.settle();
    let (last, time) = (node.number, node.time);
    drop(node);
    let mut node = Node::open(directory, last);
    node.time = time;
    let record = next_step(&mut node, agent, result);
    drop(node);
    let mut node = Node::open(directory, last);
    node.time = time;
    let start = Instant::now();
    node.accept(&record);
    start.elapsed()
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn the_end_of_the_longest_turn() {
    type Before = fn(&mut Node, AgentRef);
    let shapes: [(&str, Before); 4] = [
        ("48 MB of answers", long_answers),
        ("16 MB of values, replacing as much", long_values),
        ("9,900 steps", many_steps),
        ("64 MB of answers not taken in", many_answers),
    ];
    for (name, before) in shapes {
        let failed = StepResult::Failed("enough".to_owned());
        for (how, result) in [("done", done(vec![])), ("failed", failed)] {
            let directory = tempfile::tempdir().unwrap();
            let took = last_record(directory.path(), before, result);
            println!("{name}, {how}: {took:?}");
        }
    }
}
