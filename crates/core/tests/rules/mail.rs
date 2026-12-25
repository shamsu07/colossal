//! Messages between agents and from outside, by 3.1 and 3.6 of the design.

use colossal_core::{
    AgentId, Body, Breach, Caller, Effect, Event, Level, Limits, Part, Reason, Record, Refusal,
    Request, limits,
};

use crate::by_hand::one_agent;
use crate::scripts::request;
use crate::world::World;

const MB: usize = 1 << 20;

pub(crate) fn from(caller: u64, world: &World, nonce: u64) -> Request {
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
fn a_message_from_outside_is_only_so_long() {
    let mut world = one_agent(Limits::NONE);
    let message = |size| Record::Message {
        request: request(&world, 5),
        to: AgentId(1),
        text: vec![b'x'; size],
    };
    let (long, longest) = (message(MB + 1), message(MB));
    assert_eq!(world.apply(long), Err(Refusal::TooLarge));
    world.apply(longest).unwrap();
}

#[test]
fn an_inbox_takes_so_many_messages_and_so_many_from_one_sender() {
    let mut world = one_agent(Limits::NONE);
    let message = |request| Record::Message {
        request,
        to: AgentId(1),
        text: vec![],
    };
    let share = u64::from(limits::INBOX / limits::SHARES);
    // The first message came from caller 1.
    for (caller, nonces) in [(1, 1..share), (2, 0..share), (3, 0..share), (4, 0..share)] {
        for nonce in nonces {
            world.apply_unchecked(message(from(caller, &world, nonce + 10)));
        }
        if caller < 4 {
            let more = message(from(caller, &world, 0));
            assert_eq!(
                world.try_unchecked(more),
                Err(Refusal::NoRoom(Level::Agent))
            );
        }
    }
    let other = message(from(5, &world, 0));
    assert_eq!(
        world.try_unchecked(other),
        Err(Refusal::NoRoom(Level::Agent))
    );
}

#[test]
fn all_senders_together_fill_an_inbox_only_so_far() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![]);
    let message = |request| Record::Message {
        request,
        to: AgentId(1),
        text: vec![b'x'; MB],
    };
    for caller in 1..=limits::INBOX_BYTES / u64::try_from(MB).unwrap() {
        world.apply_unchecked(message(from(caller, &world, 50)));
    }
    let more = message(from(99, &world, 1));
    assert_eq!(
        world.try_unchecked(more),
        Err(Refusal::NoRoom(Level::Agent))
    );
}

#[test]
fn messages_without_room_wait_with_their_sender_and_arrive_in_order() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    world.finishes(2, vec![]);
    let large = |text: &str| Effect::Send {
        to: AgentId(2),
        text: format!("{text}{}", "x".repeat(900_000)).into_bytes(),
    };
    world.finishes(
        1,
        "abcde"
            .split("")
            .filter(|it| !it.is_empty())
            .map(large)
            .collect(),
    );
    // Four fit into the share of a sender. This one would too, but must not overtake the fifth.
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
