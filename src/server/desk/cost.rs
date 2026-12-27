//! What it costs the server's loop to read for people.
//!
//! `cargo test --release --lib server::desk::cost -- --ignored --nocapture`

use std::time::Instant;

use colossal_core::Effect;
use colossal_core::testing::scripts::{HOME, ROOM, done};
use colossal_door::{Page, Path, Question};

use super::testing::{World, asks};
use super::*;

const AGENTS: u64 = 50_000;

/// Many agents that sleep, 500 that ask something, one that asks much, and one with a long list.
fn fill(world: &mut World) {
    for number in 0..AGENTS {
        let agent = world.agent(number, HOME);
        world.step(agent, done(vec![]));
    }
    for number in 0..500 {
        let agent = world.agent(number, ROOM);
        world.step(agent, asks(1, 1_000));
    }
    let agent = world.agent(500, ROOM);
    world.step(agent, asks(100, 70_000));
    let agent = world.agent(501, ROOM);
    let item = |_| Effect::Append {
        list: "list".into(),
        item: vec![b'1'; 1_000],
    };
    world.step(agent, done((0..900).map(item).collect()));
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn reads_in_the_loop() {
    let directory = tempfile::tempdir().unwrap();
    let mut world = World::new(directory.path());
    fill(&mut world);
    let checkpoint = world.store.checkpoint().unwrap().unwrap();
    let written = checkpoint.write().unwrap();
    world.store.finish(&written).unwrap();
    let last = world.last;
    drop((world, written));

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
            "a stuck page where all sleep",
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
        let world = World::open(directory.path(), last);
        let path: Path = place.parse().unwrap();
        let mut took = Vec::new();
        for _ in 0..20 {
            let question = question.clone();
            let start = Instant::now();
            let answer = questions::answer(world.rows(), &world.visitor(), &path, question);
            took.push(start.elapsed());
            assert!(matches!(answer, Ok(Reaction::Answer(Answer::Found(_)))));
        }
        let first = took[0];
        took.sort();
        println!("{what}: {first:?} at first, then {:?}", took[10]);
    }
}
