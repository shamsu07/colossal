use colossal_core::{
    AgentChange, AgentRef, Build, Command, Digest, Effect, Limits, Micros, Money, Section, Time,
};
use colossal_steps::testing::{HOME, World};

use super::*;

const BUILD: Build = Build {
    engine: Digest([1; 32]),
    start: Digest([2; 32]),
};

/// An agent that has a message.
fn world() -> (World, AgentRef) {
    let mut world = World::new(1, Limits::NONE);
    let program = world.add_program(BUILD, "a program");
    let agent = world.make_agent("anna", &program, "1");
    (world, agent)
}

/// The record of a step that was given this and came to this.
fn step_of(run: &Run, effects: Vec<Effect>) -> Step {
    Step {
        agent: run.next.agent,
        turn: run.next.turn,
        step: run.next.step,
        given: run.next.given.clone(),
        events: 1,
        ran: Micros(1),
        digest: Digest([3; 32]),
        result: StepResult::Open(effects),
    }
}

fn say(world: &mut World) {
    let another = Command::Message {
        boundary: HOME,
        name: "anna".into(),
        text: b"another".to_vec(),
        otherwise_make: None,
    };
    world.command(another).unwrap();
}

#[test]
fn a_step_is_given_what_it_was_given_then() {
    let (mut world, agent) = world();
    let run = world.next_run(agent).unwrap();
    let step = step_of(&run, Vec::new());
    // Before its record comes another message, and something else is spent.
    say(&mut world);
    let mut later = step.clone();
    later.given.left.money = Money(5);
    let mut right = run.clone();
    right.next.given = later.given.clone();
    assert_ne!(world.next_run(agent).unwrap().next.events, run.next.events);
    assert_eq!(given(&world.state, &later).unwrap(), Ok(right));
}

#[test]
fn a_step_that_the_log_refused_is_not_run() {
    let (mut world, agent) = world();
    let run = world.next_run(agent).unwrap();
    let step = step_of(&run, Vec::new());
    let mut later = step.clone();
    later.step.0 += 1;
    let mut more = step.clone();
    more.events = 2;
    for step in [&later, &more] {
        assert_eq!(given(&world.state, step).unwrap(), Err(Unchecked::Refused));
    }
    let change = AgentChange::Hold;
    world.command(Command::Agent { agent, change }).unwrap();
    assert_eq!(given(&world.state, &step).unwrap(), Err(Unchecked::Refused));
}

#[test]
fn a_step_whose_program_is_gone_is_not_run() {
    let (mut world, agent) = world();
    let run = world.next_run(agent).unwrap();
    let nap = Effect::Timer {
        tag: "nap".into(),
        at: Time(0),
    };
    world.save(Record::Step(step_of(&run, vec![nap]))).unwrap();
    while world.next_run(agent).is_none() {
        assert!(world.wait());
    }
    let run = world.next_run(agent).unwrap();
    let step = step_of(&run, Vec::new());
    assert_eq!(given(&world.state, &step).unwrap(), Ok(run));
    let version = Key::Boundary(HOME, Section::Version(step.given.code));
    world.state.remove(&version).unwrap();
    assert_eq!(given(&world.state, &step).unwrap(), Err(Unchecked::Gone));
}
