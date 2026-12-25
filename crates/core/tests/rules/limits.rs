//! What an agent may take, and what happens when there is no more.

use colossal_core::{
    AgentId, Attempt, BoundaryId, Breach, Caller, CodeVersion, Effect, Key, Level, Limits, Millis,
    Money, NewAgent, Outcome, Part, Reason, Record, Refusal, Request, Row, Sending, StepResult,
    Task, Terms, Time, limits,
};

use crate::by_hand::{answered, append, attempt, one_agent, outcomes, set, without_clock};
use crate::mail::from;
use crate::scripts::{HOME, call, request};
use crate::world::World;

const MB: usize = 1 << 20;

fn receive(world: &World, tag: &str) -> Effect {
    Effect::Receive {
        tag: tag.into(),
        deadline: world.time,
    }
}

fn ask(world: &World, room: u64) -> Effect {
    Effect::Ask {
        tag: "ask".into(),
        deadline: Time(world.time.0 + 60_000),
        question: vec![],
        room,
    }
}

fn call_with_room(world: &World, tag: &str, room: u64) -> Effect {
    Effect::Call {
        tag: tag.into(),
        deadline: Time(world.time.0 + 60_000),
        request: vec![],
        terms: Terms {
            sending: Sending::Repeat,
            worst: Money(1),
            room,
        },
    }
}

#[test]
fn a_step_that_breaks_a_limit_fails_and_does_nothing() {
    let world = one_agent(Limits::NONE);
    let timer = |number: usize| Effect::Timer {
        tag: number.to_string().as_str().into(),
        at: world.time,
    };
    let large = "x".repeat(MB + 1);
    let fits = "x".repeat(MB);
    let cases = [
        (
            (0..1_001).map(|_| set("a", "")).collect(),
            Breach::TooManyEffects,
        ),
        (
            (0..9).map(|_| set("a", &fits)).collect(),
            Breach::TooManyEffects,
        ),
        (vec![set(&"n".repeat(257), "")], Breach::NameTooLong),
        (vec![set("a", &large)], Breach::TooLarge),
        (vec![append("a", &large)], Breach::TooLarge),
        (
            vec![call_with_room(&world, "a", limits::ANSWER + 1)],
            Breach::AnswerTooLarge,
        ),
        (
            vec![ask(&world, limits::ANSWER + 1)],
            Breach::AnswerTooLarge,
        ),
        (vec![ask(&world, u64::MAX)], Breach::AnswerTooLarge),
        (
            (0..9).map(|_| ask(&world, limits::ANSWER)).collect(),
            Breach::NoRoom(Level::Agent),
        ),
        (
            vec![receive(&world, "a"), receive(&world, "b")],
            Breach::AlreadyReceiving,
        ),
    ];
    for (effects, breach) in cases {
        let mut world = world.clone();
        let step = world.step(1, StepResult::Done(effects));
        world.apply(Record::Step(step)).unwrap();
        let failure = world.failure(1, 1);
        let reason = &failure.unwrap_or_else(|| panic!("no {breach:?}")).reason;
        assert_eq!(*reason, Reason::Broke(breach));
        assert_eq!(world.by_id(1).waits, 0);
    }

    let mut full = world.clone();
    full.finishes(1, (0..1_000).map(timer).collect());
    let mut full = full.with_message(1, "one more");
    full.finishes(1, vec![timer(1_000)]);
    let reason = &full.failure(1, 2).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::TooManyWaits));
}

#[test]
fn an_agent_over_its_boundary_s_bytes_can_still_delete() {
    let bytes = 2_000;
    let limits = Limits {
        bytes,
        ..Limits::NONE
    };
    let mut world = one_agent(limits);
    world.finishes(1, vec![set("a", &"x".repeat(1_500))]);
    let mut world = world.with_message(1, "more");
    world.finishes(1, vec![set("b", &"x".repeat(500))]);
    let reason = &world.failure(1, 2).unwrap().reason;
    let full = Level::Boundary(HOME);
    assert_eq!(*reason, Reason::Broke(Breach::NoRoom(full)));

    let mut world = world.with_message(1, "less");
    world.finishes(1, vec![Effect::Delete { name: "a".into() }]);
    assert_eq!(world.failure(1, 3), None);
    assert!(world.boundary(HOME).bytes < 500);
}

#[test]
fn an_agent_far_over_a_lowered_limit_can_still_shrink() {
    let mut world = one_agent(Limits::NONE);
    let large = "x".repeat(1_500);
    world.finishes(1, vec![set("a", &large), set("b", &large)]);
    let mut world = world.with_message(1, "less");
    let limits = Limits {
        bytes: 1_000,
        ..Limits::NONE
    };
    world.apply_unchecked(Record::SetLimits { id: HOME, limits });
    let mut grown = world.clone();
    let step = grown.step(1, StepResult::Done(vec![set("c", &large)]));
    grown.apply_unchecked(Record::Step(step));
    assert!(grown.failure(1, 2).is_some());

    let delete = Effect::Delete { name: "a".into() };
    let step = world.step(1, StepResult::Done(vec![delete]));
    world.apply_unchecked(Record::Step(step));
    assert_eq!(world.failure(1, 2), None);
    assert!((1_000..2_000).contains(&world.boundary(HOME).bytes));
}

#[test]
fn an_agent_has_only_so_much_state() {
    let mut world = one_agent(Limits::NONE);
    let agent = world.agent(1);
    // As if it had as much already, which would take a while to write.
    let head = world.state.get_mut(&Key::Agent(agent, Part::Head));
    let Some(Row::Agent(head)) = head else {
        panic!("{agent} has no head");
    };
    head.bytes = limits::STATE - 1_000;
    let step = world.step(1, StepResult::Done(vec![set("a", &"x".repeat(2_000))]));
    world.apply_unchecked(Record::Step(step));
    let reason = &world.failure(1, 1).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::NoRoom(Level::Agent)));
}

#[test]
fn a_record_of_time_does_only_so_much() {
    let mut world = one_agent(Limits::NONE);
    let timers = (0..150).map(|number| Effect::Timer {
        tag: number.to_string().as_str().into(),
        at: world.time,
    });
    let timers = timers.collect();
    world.finishes(1, timers);
    world.passes(Millis(0));
    assert_eq!(world.by_id(1).waits, 50);
    world.passes(Millis(0));
    assert_eq!(world.by_id(1).waits, 0);
}

#[test]
fn a_call_without_room_waits_until_there_is_some() {
    let mut world = one_agent(Limits::NONE);
    let calls = (0..9).map(|number| {
        let tag = number.to_string();
        call_with_room(&world, &tag, limits::ANSWER)
    });
    let calls = calls.collect();
    world.opens(1, calls);
    let ninth = attempt(&world, 1, 1, 1, 8);
    assert_eq!(world.by_id(1).owed, limits::OWED);
    assert!(!world.has_task(&Task::Send(ninth)));
    world.passes(limits::NO_ROOM);
    assert!(!world.has_task(&Task::Send(ninth)));
    world
        .settle(attempt(&world, 1, 1, 1, 0), answered(1))
        .unwrap();
    world.passes(limits::NO_ROOM);
    assert!(world.has_task(&Task::Send(ninth)));
}

#[test]
fn a_call_waits_for_room_in_its_boundary() {
    let small = Limits {
        bytes: 3_000,
        ..Limits::NONE
    };
    let mut world = one_agent(small);
    world.finishes(1, vec![set("a", &"x".repeat(2_000))]);
    let mut world = world.with_message(1, "go on");
    let large = call_with_room(&world, "large", 2_000);
    world.opens(1, vec![large]);
    let large = attempt(&world, 1, 2, 1, 0);
    assert!(!world.has_task(&Task::Send(large)));
    let bytes = 5_000;
    let limits = Limits { bytes, ..small };
    world.apply(Record::SetLimits { id: HOME, limits }).unwrap();
    world.passes(limits::NO_ROOM);
    assert!(world.has_task(&Task::Send(large)));
}

#[test]
fn an_answer_that_is_longer_than_allowed_is_dropped_and_paid() {
    let mut world = one_agent(Limits::NONE);
    let short = call_with_room(&world, "short", 2);
    world.opens(1, vec![short]);
    world
        .settle(attempt(&world, 1, 1, 1, 0), answered(1))
        .unwrap();
    assert_eq!(outcomes(&world.input(1)), [Outcome::TooLarge]);
    assert_eq!(world.boundary(HOME).spending[2].spent, Money(1));
}

#[test]
fn a_step_is_given_so_much_at_once() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![]);
    let message = |world: &World, number: u64, size| Record::Message {
        request: from(1, world, number + 10),
        to: AgentId(1),
        text: [number.to_be_bytes().to_vec(), vec![b'x'; size]].concat(),
    };
    let mut large = world.clone();
    for number in 0..300 {
        world.apply_unchecked(message(&world, number, 0));
    }
    assert_eq!(world.input(1).events.len(), limits::EVENTS_IN_STEP);
    for number in 0..3 {
        large.apply_unchecked(message(&large, number, MB / 2 - 8));
    }
    assert_eq!(large.input(1).events.len(), 2);
}

#[test]
fn an_agent_has_so_many_helpers() {
    let mut world = one_agent(Limits::NONE);
    let helper = |id: u32| {
        Effect::Make(NewAgent {
            id: AgentId(id.into()),
            boundary: HOME,
            code: CodeVersion(1),
            text: vec![],
        })
    };
    let helpers = (0..limits::HELPERS).map(|id| helper(id + 2)).collect();
    let step = world.step(1, StepResult::Done(helpers));
    world.apply_unchecked(Record::Step(step));
    world.apply_unchecked(Record::Message {
        request: request(&world, 5),
        to: AgentId(1),
        text: vec![],
    });
    let step = world.step(1, StepResult::Done(vec![helper(9_999)]));
    world.apply_unchecked(Record::Step(step));
    let reason = &world.failure(1, 2).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::TooManyHelpers));
}

#[test]
fn a_person_answers_a_question_once_and_as_long_as_allowed() {
    let mut world = one_agent(Limits::NONE);
    let effects = vec![ask(&world, 3), call_with_room(&world, "call", 3)];
    world.opens(1, effects);
    let (question, other) = (
        attempt(&world, 1, 1, 1, 0).call,
        attempt(&world, 1, 1, 1, 1).call,
    );
    let answer = |question, text: &str| Record::Answer {
        question,
        text: text.into(),
    };
    assert_eq!(world.apply(answer(other, "yes")), Err(Refusal::NoWait));
    assert_eq!(
        world.apply(answer(question, "maybe")),
        Err(Refusal::TooLarge)
    );
    world.apply(answer(question, "yes")).unwrap();
    assert_eq!(world.apply(answer(question, "no")), Err(Refusal::NoWait));
    assert_eq!(
        outcomes(&world.input(1)),
        [Outcome::Answered(b"yes".to_vec())]
    );
}

#[test]
fn a_request_is_heard_once_for_as_long_as_it_can_be_repeated() {
    let mut world = one_agent(Limits::NONE);
    let once = request(&world, 7);
    let message = |request: Request| Record::Message {
        request,
        to: AgentId(1),
        text: format!("from {}", request.caller.0).into_bytes(),
    };
    world.apply(message(once)).unwrap();
    let before = without_clock(&world.state);
    let repeated = world.apply(message(once));
    assert!(matches!(repeated, Err(Refusal::Repeated(_))));
    let mut other = once;
    other.digest.0[0] ^= 1;
    assert_eq!(world.apply(message(other)), Err(Refusal::RequestReused));
    let mut early = once;
    early.id.made = Time(world.time.0 + limits::REQUEST.0 + 1);
    assert_eq!(world.apply(message(early)), Err(Refusal::RequestExpired));
    let elsewhere = Request {
        caller: Caller(2),
        ..once
    };
    assert_eq!(without_clock(&world.state), before);
    world.apply(message(elsewhere)).unwrap();

    world.passes(limits::REQUEST);
    assert_eq!(world.apply(message(once)), Err(Refusal::RequestExpired));
    let receipts = world
        .state
        .keys()
        .filter(|key| matches!(key, colossal_core::Key::Request(..)));
    assert_eq!(receipts.count(), 0);
}

#[test]
fn time_never_goes_back() {
    let mut world = one_agent(Limits::NONE);
    let late = world.time;
    world.time = Time(late.0 - 5_000);
    assert_eq!(world.input(1).given.time, late);
    let ask = call("it", Sending::Repeat, late);
    world.opens(1, vec![ask]);
    let Attempt { call: name, .. } = attempt(&world, 1, 1, 1, 0);
    let since = world.call(name).unwrap().held().unwrap().1;
    assert_eq!(since, late);
}

#[test]
fn a_long_list_is_cut_in_several_goes() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, (0..350).map(|_| append("a", "x")).collect());
    let mut world = world.with_message(1, "cut");
    let cut = Effect::Cut {
        list: "a".into(),
        items: 1_000,
    };
    world.finishes(1, vec![cut]);
    let items = |world: &World| world.count(|part| matches!(part, Part::Item(..)));
    assert_eq!(items(&world), 250);
    let mut world = world.with_message(1, "look");
    assert!(world.input(1).lists.first.is_empty());
    // What is added in the meantime stays.
    world.finishes(1, vec![append("a", "new")]);
    world.passes(Millis(0));
    assert_eq!(items(&world), 1);
}

#[test]
fn a_helper_stays_inside_its_maker_s_boundary() {
    let mut world = one_agent(Limits::NONE);
    for boundary in [crate::scripts::TOP, BoundaryId(99)] {
        let new = NewAgent {
            id: AgentId(5),
            boundary,
            code: CodeVersion(1),
            text: vec![],
        };
        let turn = world.by_id(1).turn.0 + 1;
        world.finishes(1, vec![Effect::Make(new)]);
        let reason = &world.failure(1, turn).unwrap().reason;
        assert_eq!(*reason, Reason::Broke(Breach::OutsideBoundary));
        world = world.with_message(1, &format!("again {turn}"));
    }
}
