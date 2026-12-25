//! What an agent may take, and what happens when there is no more.

use colossal_core::{
    AgentId, Attempt, Body, BoundaryId, Breach, Caller, Effect, Event, Level, Limits, Millis,
    Money, Outcome, Part, Reason, Record, Refusal, Request, Sending, StepResult, Task, Terms, Time,
    limits,
};

use crate::by_hand::{answered, append, attempt, one_agent, outcomes, set, without_clock};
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

fn from(caller: u64, world: &World, nonce: u64) -> Request {
    Request {
        caller: Caller(caller),
        ..request(world, nonce)
    }
}

#[test]
fn one_sender_fills_only_its_share_of_an_inbox() {
    let mut world = one_agent(Limits::NONE);
    // The world checks everything after each record, so a few large messages have to do.
    let message = |request: Request| {
        // Texts differ, so that the bench can tell the messages apart.
        let mut text = request.id.nonce.to_be_bytes().to_vec();
        text.push(u8::try_from(request.caller.0).unwrap());
        text.resize(MB, b'x');
        Record::Message {
            request,
            to: AgentId(1),
            text,
        }
    };
    for nonce in 0..4 {
        let request = from(7, &world, nonce);
        world.apply(message(request)).unwrap();
    }
    let request = from(7, &world, 4);
    let full = Err(Refusal::NoRoom(Level::Agent));
    assert_eq!(world.apply(message(request)), full);
    let request = from(8, &world, 4);
    world.apply(message(request)).unwrap();
}

#[test]
fn messages_without_room_wait_with_their_sender_and_arrive_in_order() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    world.finishes(2, vec![]);
    let large = |text: &str| Effect::Send {
        to: AgentId(2),
        text: format!("{text}{}", "x".repeat(MB - 1)).into_bytes(),
    };
    world.finishes(
        1,
        "abcde"
            .split("")
            .filter(|it| !it.is_empty())
            .map(large)
            .collect(),
    );
    let small = Effect::Send {
        to: AgentId(2),
        text: b"f".to_vec(),
    };
    let mut world = world.with_message(1, "more");
    world.finishes(1, vec![small]);
    assert_eq!(world.count(|part| matches!(part, Part::Outgoing(..))), 2);

    let mut heard = Vec::new();
    while world.by_id(2).is_ready() {
        for event in world.input(2).events {
            if let Event::Message(message) = event
                && let Body::Text(text) = message.body
            {
                heard.push(text[0]);
            }
        }
        world.finishes(2, vec![]);
        world.passes(limits::NO_ROOM);
    }
    assert_eq!(heard, b"abcdef");
    assert_eq!(world.by_id(1).bytes, 0);
}

#[test]
fn a_message_that_waits_for_an_agent_that_ends_comes_back() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    let large = |first: u8| Effect::Send {
        to: AgentId(2),
        text: [vec![first], vec![b'x'; MB - 1]].concat(),
    };
    world.finishes(1, (0..5).map(large).collect());
    let agent = world.agent(2);
    world.apply(Record::End { agent }).unwrap();
    world.passes(limits::NO_ROOM);
    assert_eq!(world.input(1).events, [Event::Returned { to: AgentId(2) }]);
    world.finishes(1, vec![large(5)]);
    assert_eq!(world.input(1).events, [Event::Returned { to: AgentId(2) }]);
}

#[test]
fn a_message_sets_off_a_thousand_others_at_most() {
    let mut world = one_agent(Limits::NONE);
    let on = || Effect::Send {
        to: AgentId(1),
        text: b"on".to_vec(),
    };
    for _ in 0..limits::CHAIN {
        world.finishes(1, vec![on()]);
    }
    let last = world.by_id(1).turn.0 + 1;
    world.finishes(1, vec![on()]);
    let reason = &world.failure(1, last).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::ChainTooLong));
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
        let new = colossal_core::NewAgent {
            id: AgentId(5),
            boundary,
            code: colossal_core::CodeVersion(1),
            text: vec![],
        };
        let turn = world.by_id(1).turn.0 + 1;
        world.finishes(1, vec![Effect::Make(new)]);
        let reason = &world.failure(1, turn).unwrap().reason;
        assert_eq!(*reason, Reason::Broke(Breach::OutsideBoundary));
        world = world.with_message(1, &format!("again {turn}"));
    }
}
