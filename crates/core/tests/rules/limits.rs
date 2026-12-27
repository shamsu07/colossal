//! What an agent may take, and what happens when there is no more.

use std::sync::Arc;

use colossal_core::{
    Attempt, Breach, Command, Effect, Key, Less, Limits, Millis, Money, NewCall, Outcome, Part,
    Place, Reason, Record, Refusal, Request, Row, Sending, StepResult, Task, Time, limits,
};

use crate::by_hand::{answered, append, attempt, one_agent, outcomes, set, timer, without_clock};

use crate::scripts::{HOME, call, done, helper, limit, message, request};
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
    Effect::Call(NewCall {
        tag: tag.into(),
        tool: None,
        address: "https://provider.test/".to_owned(),
        content: vec![],
        less: Less {
            worst: Some(Money(1)),
            room: Some(room),
            deadline: Some(Time(world.time.0 + 60_000)),
            ..Less::default()
        },
    })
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
        (vec![set(&"n".repeat(257), "")], Breach::BadName),
        (vec![set("", "")], Breach::BadName),
        (vec![set("a", &large)], Breach::TooLarge),
        (vec![append("a", &large)], Breach::TooLarge),
        (
            vec![ask(&world, limits::ANSWER + 1)],
            Breach::AnswerTooLarge,
        ),
        (vec![ask(&world, u64::MAX)], Breach::AnswerTooLarge),
        (
            (0..9).map(|_| ask(&world, limits::ANSWER)).collect(),
            Breach::NoRoom(Place::Agent(world.agent(1))),
        ),
        (
            vec![receive(&world, "a"), receive(&world, "b")],
            Breach::AlreadyReceiving,
        ),
    ];
    for (effects, breach) in cases {
        let mut world = world.clone();
        let step = world.step(1, done(effects));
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
    let bytes = 2_600;
    let limits = Limits {
        bytes,
        ..Limits::NONE
    };
    let mut world = one_agent(limits);
    world.finishes(1, vec![set("a", &"x".repeat(1_500))]);
    let mut world = world.with_message(1, "more");
    world.finishes(1, vec![set("b", &"x".repeat(500))]);
    let reason = &world.failure(1, 2).unwrap().reason;
    let full = Place::Boundary(HOME);
    assert_eq!(*reason, Reason::Broke(Breach::NoRoom(full)));

    let mut world = world.with_message(1, "less");
    world.finishes(1, vec![Effect::Delete { name: "a".into() }]);
    assert_eq!(world.failure(1, 3), None);
    assert!(world.boundary(HOME).budget.bytes < 1_000);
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
    world.apply_unchecked(world.commanded(limit(HOME, limits)));
    let mut grown = world.clone();
    let step = grown.step(1, done(vec![set("c", &large)]));
    grown.apply_unchecked(Record::Step(step));
    assert!(grown.failure(1, 2).is_some());

    let delete = Effect::Delete { name: "a".into() };
    let step = world.step(1, done(vec![delete]));
    world.apply_unchecked(Record::Step(step));
    assert_eq!(world.failure(1, 2), None);
    assert!((1_500..2_500).contains(&world.boundary(HOME).budget.bytes));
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
    Arc::make_mut(head).bytes = limits::STATE - 1_000;
    let step = world.step(1, done(vec![set("a", &"x".repeat(2_000))]));
    world.apply_unchecked(Record::Step(step));
    let reason = &world.failure(1, 1).unwrap().reason;
    assert_eq!(
        *reason,
        Reason::Broke(Breach::NoRoom(Place::Agent(world.agent(1))))
    );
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

/// There may not be room for as long as the others are out, so waiting must cost next to nothing, as it
/// does for messages.
#[test]
fn a_call_that_waits_for_long_is_tried_once_a_minute() {
    let mut world = one_agent(Limits::NONE);
    let hour = Some(Time(world.time.0 + 3_600_000));
    let calls = (0..9).map(|number| {
        let mut call = call_with_room(&world, &number.to_string(), limits::ANSWER);
        if let Effect::Call(call) = &mut call {
            call.less.deadline = hour;
        }
        call
    });
    let calls = calls.collect();
    world.opens(1, calls);
    let mut tries = 0;
    let end = world.time.after(Millis(3_000_000));
    while let Some(time) = world.next_due().filter(|time| *time < end) {
        world.time = time;
        world.apply_unchecked(Record::Tick);
        tries += 1;
    }
    assert!((50..65).contains(&tries), "{tries}");
}

#[test]
fn a_call_waits_for_room_in_its_boundary() {
    let small = Limits {
        bytes: 3_500,
        ..Limits::NONE
    };
    let mut world = one_agent(small);
    world.finishes(1, vec![set("a", &"x".repeat(2_000))]);
    let mut world = world.with_message(1, "go on");
    let large = call_with_room(&world, "large", 2_000);
    world.opens(1, vec![large]);
    let large = attempt(&world, 1, 2, 1, 0);
    assert!(!world.has_task(&Task::Send(large)));
    let bytes = 5_500;
    let limits = Limits { bytes, ..small };
    world.command(limit(HOME, limits)).unwrap();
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
    assert_eq!(world.boundary(HOME).budget.spending[2].spent, Money(1));
}

#[test]
fn a_step_is_given_so_much_at_once() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![]);
    let sized = |world: &World, number: u64, size| {
        let text = [number.to_be_bytes().to_vec(), vec![b'x'; size]].concat();
        message(request(world, number + 10), text)
    };
    let mut large = world.clone();
    for number in 0..300 {
        world.apply_unchecked(sized(&world, number, 0));
    }
    assert_eq!(world.input(1).events.len(), limits::EVENTS_IN_STEP);
    for number in 0..3 {
        large.apply_unchecked(sized(&large, number, MB / 2 - 8));
    }
    assert_eq!(large.input(1).events.len(), 2);
}

#[test]
fn an_agent_has_so_many_helpers() {
    let mut world = one_agent(Limits::NONE);
    let helpers = (0..limits::INSIDE).map(|id| helper(u64::from(id) + 2));
    let helpers = helpers.collect();
    let step = world.step(1, done(helpers));
    world.apply_unchecked(Record::Step(step));
    world.apply_unchecked(message(request(&world, 5), vec![]));
    let step = world.step(1, done(vec![helper(9_999)]));
    world.apply_unchecked(Record::Step(step));
    let reason = &world.failure(1, 2).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::TooManyInside));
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
    let answer = |question, text: &str| Command::Answer {
        question,
        text: text.into(),
    };
    assert_eq!(world.command(answer(other, "yes")), Err(Refusal::NoWait));
    assert_eq!(
        world.command(answer(question, "maybe")),
        Err(Refusal::TooLarge)
    );
    world.command(answer(question, "yes")).unwrap();
    assert_eq!(world.command(answer(question, "no")), Err(Refusal::NoWait));
    assert_eq!(
        outcomes(&world.input(1)),
        [Outcome::Answered(b"yes".to_vec())]
    );
}

#[test]
fn a_request_is_heard_once_for_as_long_as_it_can_be_repeated() {
    let mut world = one_agent(Limits::NONE);
    let another = world.add_person();
    let once = request(&world, 7);
    let told = |request: Request| {
        let text = format!("from {}", request.caller.number.0);
        message(request, text.into_bytes())
    };
    world.apply(told(once)).unwrap();
    let before = without_clock(&world.state);
    let repeated = world.apply(told(once));
    assert!(matches!(repeated, Err(Refusal::Repeated(_))));
    let mut other = once;
    other.digest.0[0] ^= 1;
    assert_eq!(world.apply(told(other)), Err(Refusal::RequestReused));
    let mut early = once;
    early.id.made = Time(world.time.0 + limits::REQUEST.0 + 1);
    assert_eq!(world.apply(told(early)), Err(Refusal::RequestExpired));
    let elsewhere = Request {
        caller: another,
        ..once
    };
    assert_eq!(without_clock(&world.state), before);
    world.apply(told(elsewhere)).unwrap();

    world.finishes(1, vec![]);
    world.passes(limits::REQUEST);
    assert_eq!(world.apply(told(once)), Err(Refusal::RequestExpired));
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
    const LEN: usize = 4_500;
    let mut world = one_agent(Limits::NONE);
    for _ in 0..LEN / 900 {
        let mut effects: Vec<_> = (0..900).map(|_| append("a", "")).collect();
        effects.push(timer(&world, "soon", 0));
        let step = world.step(1, StepResult::Open(effects));
        world.apply_unchecked(Record::Step(step));
        world.apply_unchecked(Record::Tick);
    }
    world.finishes(1, vec![]);
    let mut world = world.with_message(1, "cut");
    let cut = Effect::Cut {
        list: "a".into(),
        items: 10_000,
    };
    world.finishes(1, vec![cut]);
    let items = |world: &World| world.count(|part| matches!(part, Part::Item(..)));
    let most = limits::BYTES_AT_ONCE / limits::ROW;
    assert!(items(&world) > 0 && items(&world) >= LEN - usize::try_from(most).unwrap());
    let mut world = world.with_message(1, "look");
    assert!(world.input(1).start.unwrap().lists.first.is_empty());
    // What is added in the meantime stays.
    world.finishes(1, vec![append("a", "new")]);
    world.passes(Millis(0));
    assert_eq!(items(&world), 1);
}
