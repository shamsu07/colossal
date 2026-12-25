//! Turns and steps, by the rules in 3.1 of the design.

use colossal_core::{
    AgentChange, AgentId, Body, Breach, CodeVersion, Effect, Event, Held, HoldCause, Limits,
    Micros, Millis, Name, NewAgent, Outcome, Part, Reason, Record, Refusal, Sending, Step,
    StepNumber, StepResult, Time, items, limits, value,
};

use crate::by_hand::{answered, append, attempt, one_agent, outcomes, set};
use crate::scripts::{HOME, call};
use crate::world::World;

fn timer(world: &World, tag: &str, minutes: u64) -> Effect {
    Effect::Timer {
        tag: tag.into(),
        at: Time(world.time.0 + minutes * 60_000),
    }
}

/// An open turn whose first step wrote and called.
fn open_turn() -> World {
    let mut world = one_agent(Limits::NONE);
    let ask = call("model", Sending::Repeat, world.time);
    world.opens(1, vec![set("a", "1"), append("talk", "hello"), ask]);
    world
}

#[test]
fn each_step_sees_the_writes_before_it_and_nobody_else_does_until_the_turn_is_done() {
    let mut world = open_turn();
    let agent = world.agent(1);
    let ask = attempt(&world, 1, 1, 1, 2);
    world.settle(ask, answered(5)).unwrap();
    let later = timer(&world, "later", 1);
    let writes = vec![
        set("a", "2"),
        append("talk", "yes"),
        Effect::Cut {
            list: "talk".into(),
            items: 1,
        },
        later,
    ];
    world.opens(1, writes);

    let read = |step| value(&world.state, agent, &"a".into(), StepNumber(step)).unwrap();
    let talk = |step| items(&world.state, agent, &"talk".into(), 0..9, StepNumber(step)).unwrap();
    assert_eq!((read(1), talk(1)), (None, vec![]));
    assert_eq!(
        (read(2), talk(2)),
        (Some(b"1".to_vec()), vec![b"hello".to_vec()])
    );
    assert_eq!(
        (read(3), talk(3)),
        (Some(b"2".to_vec()), vec![b"yes".to_vec()])
    );

    world.passes(Millis(60_000));
    let input = world.input(1);
    assert_eq!(input.values.first, [(Name::from("a"), b"2".to_vec())]);
    assert_eq!(input.lists.first, [(Name::from("talk"), 1)]);
    world.finishes(1, vec![]);
    let first = StepNumber(1);
    let saved = value(&world.state, agent, &"a".into(), first).unwrap();
    assert_eq!(saved, Some(b"2".to_vec()));
    assert_eq!(world.count(|part| matches!(part, Part::Item(..))), 1);
}

#[test]
fn a_failed_turn_leaves_the_state_and_keeps_what_it_did() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![set("a", "0"), append("talk", "before")]);
    let mut world = world.with_message(1, "next");
    let ask = call("model", Sending::Repeat, world.time);
    world.opens(1, vec![set("a", "1"), append("talk", "during"), ask]);
    let ask = attempt(&world, 1, 2, 1, 2);
    world.settle(ask, answered(5)).unwrap();
    world.does(1, StepResult::Failed("oh no".to_owned()));

    let failure = world.failure(1, 2).unwrap();
    assert_eq!(failure.reason, Reason::Threw("oh no".to_owned()));
    assert_eq!(failure.events.len(), 1);
    assert_eq!(world.count(|part| matches!(part, Part::Step(..))), 1);
    let mut world = world.with_message(1, "third");
    let input = world.input(1);
    assert_eq!(input.values.first, [(Name::from("a"), b"0".to_vec())]);
    assert_eq!(input.lists.first, [(Name::from("talk"), 1)]);
    world.finishes(1, vec![]);

    world.passes(limits::HISTORY);
    assert_eq!(world.failure(1, 2), None);
    assert_eq!(world.count(|part| matches!(part, Part::Step(..))), 0);
}

#[test]
fn messages_wait_for_the_next_turn_unless_the_code_asks_for_one() {
    let mut world = open_turn()
        .with_message(1, "second")
        .with_message(1, "third");
    let ask = attempt(&world, 1, 1, 1, 2);
    world.settle(ask, answered(5)).unwrap();
    assert_eq!(world.input(1).events.len(), 1);
    let receive = Effect::Receive {
        tag: "more".into(),
        deadline: Time(world.time.0 + 60_000),
    };
    world.opens(1, vec![receive]);
    let input = world.input(1);
    assert!(matches!(&outcomes(&input)[..], [Outcome::Received(message)]
        if message.body == Body::Text(b"second".to_vec())));
    world.finishes(1, vec![]);
    assert!(
        matches!(&world.input(1).events[..], [Event::Message(message)]
        if message.body == Body::Text(b"third".to_vec()))
    );
}

#[test]
fn a_message_goes_to_the_open_turn_that_waits_for_one() {
    let mut world = one_agent(Limits::NONE);
    let receive = Effect::Receive {
        tag: "more".into(),
        deadline: world.time.after(Millis(600_000)),
    };
    world.opens(1, vec![receive]);
    let world = world.with_message(1, "second");
    let input = world.input(1);
    assert_eq!((input.turn.0, input.step.0), (1, 2));
    assert!(matches!(&outcomes(&input)[..], [Outcome::Received(_)]));
}

#[test]
fn a_wait_for_a_message_ends_with_its_turn() {
    let mut world = one_agent(Limits::NONE);
    let receive = Effect::Receive {
        tag: "more".into(),
        deadline: world.time.after(Millis(600_000)),
    };
    let soon = timer(&world, "soon", 1);
    world.opens(1, vec![receive, soon]);
    world.passes(Millis(60_000));
    world.finishes(1, vec![]);
    assert_eq!(world.by_id(1).waits, 0);
    let world = world.with_message(1, "second");
    assert!(matches!(&world.input(1).events[..], [Event::Message(_)]));
}

#[test]
fn an_answer_to_a_turn_that_is_over_begins_another() {
    let mut world = one_agent(Limits::NONE);
    let ask = call("model", Sending::Repeat, world.time);
    world.finishes(1, vec![ask]);
    let ask = attempt(&world, 1, 1, 1, 0);
    world.settle(ask, answered(5)).unwrap();
    let input = world.input(1);
    assert_eq!((input.turn.0, input.step.0), (2, 1));
    assert_eq!(outcomes(&input), [Outcome::Answered(b"yes".to_vec())]);
}

#[test]
fn the_code_is_shown_the_waits_of_earlier_turns_as_they_were_when_the_turn_began() {
    let mut world = one_agent(Limits::NONE);
    let old = timer(&world, "old", 1);
    world.finishes(1, vec![old]);
    let mut world = world.with_message(1, "next");
    let new = timer(&world, "new", 2);
    let first = world.input(1);
    world.opens(1, vec![new]);
    world.passes(Millis(60_000));
    world.passes(Millis(60_000));

    let agent = world.agent(1);
    let seed = first.given.seed;
    let run = colossal_core::next_run(&world.state, agent, world.time, seed);
    let run = run.unwrap().unwrap();
    assert_eq!(first.waits.len(), 1);
    assert_eq!(run.past[0].0, first);
    assert_eq!(run.next.waits, first.waits);
}

#[test]
fn events_that_failed_together_are_tried_one_at_a_time() {
    let mut world = one_agent(Limits::NONE)
        .with_message(1, "bad")
        .with_message(1, "last");
    assert_eq!(world.input(1).events.len(), 3);
    world.does(1, StepResult::Failed("one of them".to_owned()));
    assert_eq!(world.count(|part| matches!(part, Part::Failure(_))), 0);
    for _ in 0..3 {
        assert_eq!(world.input(1).events.len(), 1);
        world.finishes(1, vec![]);
    }
    let world = world.with_message(1, "x").with_message(1, "y");
    assert_eq!(world.input(1).events.len(), 2);
}

#[test]
fn events_that_failed_together_in_a_later_step_are_put_aside() {
    let mut world = one_agent(Limits::NONE);
    let timers = vec![timer(&world, "a", 1), timer(&world, "b", 1)];
    world.opens(1, timers);
    world.passes(Millis(60_000));
    assert_eq!(world.input(1).events.len(), 2);
    // The first step may have called, so the turn can't begin again.
    world.does(1, StepResult::Failed("one of them".to_owned()));
    assert_eq!(world.failure(1, 1).unwrap().events.len(), 2);
    assert!(!world.by_id(1).is_ready());
}

#[test]
fn three_failed_turns_in_a_row_hold_an_agent_until_someone_resumes_it() {
    let mut world = one_agent(Limits::NONE);
    let fail = |world: World, text| {
        let mut world = world.with_message(1, text);
        world.does(1, StepResult::Failed("no".to_owned()));
        world
    };
    world.does(1, StepResult::Failed("no".to_owned()));
    world = fail(world, "2").with_message(1, "good");
    world.finishes(1, vec![]);
    world = fail(fail(fail(world, "4"), "5"), "6").with_message(1, "7");
    assert_eq!(world.by_id(1).held, Some(Held::FailedTurns));
    assert!(!world.by_id(1).is_ready());
    let agent = world.agent(1);
    world.change(agent, AgentChange::Resume).unwrap();
    assert_eq!(world.input(1).events.len(), 1);
    // It starts to count anew.
    world.does(1, StepResult::Failed("no".to_owned()));
    assert_eq!(world.by_id(1).held, None);
}

#[test]
fn a_step_that_ends_its_worker_is_held_with_its_event() {
    let mut world = one_agent(Limits::NONE);
    let step = world.step(1, StepResult::Done(vec![]));
    let agent = step.agent;
    let crash = |turn, step| Record::Hold {
        agent,
        turn,
        step,
        cause: HoldCause::Crashed,
    };
    let (turn, later) = (step.turn, StepNumber(2));
    assert_eq!(world.apply(crash(turn, later)), Err(Refusal::Stale));
    let diverged = Record::Hold {
        agent,
        turn,
        step: later,
        cause: HoldCause::Diverged,
    };
    assert_eq!(world.apply(diverged), Err(Refusal::Stale));
    world.apply(crash(step.turn, step.step)).unwrap();
    assert_eq!(world.apply(Record::Step(step)), Err(Refusal::Held));
    assert_eq!(world.by_id(1).inbox.events, 1);
}

#[test]
fn a_step_uses_up_only_events_that_it_was_given() {
    let mut world = one_agent(Limits::NONE).with_message(1, "second");
    let step = world.step(1, StepResult::Done(vec![]));
    for events in [0, 3] {
        let step = Step {
            events,
            ..step.clone()
        };
        assert_eq!(world.apply(Record::Step(step)), Err(Refusal::WrongEvents));
    }
    // The second message came while the step ran.
    world
        .apply(Record::Step(Step { events: 1, ..step }))
        .unwrap();
    assert_eq!(world.input(1).events.len(), 1);
}

#[test]
fn a_turn_ends_on_the_code_that_it_began_with() {
    let mut world = open_turn();
    let (agent, code) = (world.agent(1), CodeVersion(2));
    world.change(agent, AgentChange::Upgrade(code)).unwrap();
    let ask = attempt(&world, 1, 1, 1, 2);
    world.settle(ask, answered(5)).unwrap();
    let mut wrong = world.step(1, StepResult::Done(vec![]));
    assert_eq!(wrong.given.code, CodeVersion(1));
    wrong.given.code = code;
    assert_eq!(world.apply(Record::Step(wrong)), Err(Refusal::Stale));
    world.finishes(1, vec![]);
    assert_eq!(world.with_message(1, "next").input(1).given.code, code);
}

#[test]
fn a_person_can_end_a_turn_and_its_answers_go_to_the_next() {
    let mut world = open_turn();
    let (agent, turn) = (world.agent(1), world.by_id(1).turn);
    let old = world.step_after_answer(attempt(&world, 1, 1, 1, 2));
    world.change(agent, AgentChange::EndTurn(turn)).unwrap();
    assert_eq!(
        world.change(agent, AgentChange::EndTurn(turn)),
        Err(Refusal::Stale)
    );
    assert_eq!(world.apply(old), Err(Refusal::Stale));
    let input = world.input(1);
    assert_eq!(input.turn.0, 2);
    assert_eq!(outcomes(&input), [Outcome::Answered(b"yes".to_vec())]);
    assert_eq!(world.by_id(1).failed, 0);
}

impl World {
    /// Saves the answer and returns the record of a step that worked on it.
    fn step_after_answer(&mut self, attempt: colossal_core::Attempt) -> Record {
        self.settle(attempt, answered(5)).unwrap();
        Record::Step(self.step(1, StepResult::Done(vec![])))
    }
}

#[test]
fn an_open_turn_needs_something_to_wake_it() {
    let mut world = one_agent(Limits::NONE);
    let old = timer(&world, "old", 9);
    world.finishes(1, vec![old]);
    // The timer of the turn before wakes a turn of its own, not this one.
    let mut world = world.with_message(1, "next");
    world.opens(1, vec![set("a", "1")]);
    let reason = &world.failure(1, 2).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::NeverWakes));
}

#[test]
fn a_turn_that_takes_too_long_to_run_again_fails() {
    let mut world = open_turn();
    let ask = attempt(&world, 1, 1, 1, 2);
    world.settle(ask, answered(5)).unwrap();
    assert_eq!(world.input(1).given.left.time, Micros(999_000));
    let more = timer(&world, "more", 1);
    let mut step = world.step(1, StepResult::Open(vec![more]));
    step.ran = limits::TURN;
    world.apply(Record::Step(step)).unwrap();
    let reason = &world.failure(1, 1).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::TurnTooLong));
}

#[test]
fn an_agent_ends_itself_and_its_helpers_but_nobody_else() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    let end = |id| Effect::End { id: AgentId(id) };
    let (first, second) = (world.agent(1), world.agent(2));
    world.finishes(1, vec![end(2), end(3)]);
    world.passes(Millis(0));
    assert_eq!(world.living(), [first, second]);
    let mut world = world.with_message(1, "go");
    world.finishes(1, vec![end(1)]);
    world.passes(Millis(0));
    assert_eq!(world.living(), [second]);
}

fn helper() -> NewAgent {
    NewAgent {
        id: AgentId(2),
        boundary: HOME,
        code: CodeVersion(1),
        text: b"help".to_vec(),
    }
}

#[test]
fn what_was_due_for_a_helper_goes_when_it_ends_in_the_same_tick() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![Effect::Make(helper())]);
    let soon = timer(&world, "soon", 1);
    world.opens(2, vec![soon]);
    let agent = world.agent(1);
    world.change(agent, AgentChange::End).unwrap();
    world.passes(Millis(60_000));
    assert!(world.living().is_empty());
}

#[test]
fn a_helper_ends_with_its_maker_who_hears_of_its_failures() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![Effect::Make(helper())]);
    world.does(2, StepResult::Failed("can't".to_owned()));
    assert!(
        matches!(&world.input(1).events[..], [Event::Message(message)]
        if matches!(message.body, Body::HelperFailed(turn) if turn.0 == 1))
    );

    let agent = world.agent(1);
    world.change(agent, AgentChange::End).unwrap();
    world.passes(Millis(0));
    assert!(world.living().is_empty());
    assert_eq!(world.boundary(HOME).agents, 0);
    world.passes(limits::HISTORY);
    assert_eq!(world.count(|_| true), 0);
    assert_eq!(world.boundary(HOME).bytes, 0);
}
