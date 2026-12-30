//! Messages between agents and from outside, by 3.1 and 3.6 of the design.

use std::iter;

use colossal_core::{
    AgentChange, Body, Breach, Caller, Effect, Event, Limits, Part, Place, Reason, Recipient,
    Record, Refusal, Request, limits,
};

use crate::by_hand::one_agent;
use crate::scripts::{id, message, request};
use crate::world::World;

const MB: usize = 1 << 20;

pub(crate) fn from(caller: Caller, world: &World, nonce: u64) -> Request {
    Request {
        caller,
        ..request(world, nonce)
    }
}

#[test]
fn one_sender_fills_only_its_share_of_an_inbox() {
    let mut world = one_agent(Limits::NONE);
    let (one, other) = (world.add_person(), world.add_person());
    // The world checks everything after each record, so a few large messages have to do.
    let differs = |request: Request| {
        // Texts differ, so that the bench can tell the messages apart.
        let mut text = request.id.nonce.to_be_bytes().to_vec();
        text.push(u8::from(request.caller == one));
        text.resize(MB, b'x');
        message(request, text)
    };
    for nonce in 0..4 {
        let request = from(one, &world, nonce);
        world.apply(differs(request)).unwrap();
    }
    let request = from(one, &world, 4);
    let full = Err(Refusal::NoRoom(Place::Agent(world.agent(1))));
    assert_eq!(world.apply(differs(request)), full);
    let request = from(other, &world, 4);
    world.apply(differs(request)).unwrap();
}

#[test]
fn a_message_from_outside_is_only_so_long() {
    let mut world = one_agent(Limits::NONE);
    let sized = |size| message(request(&world, 5), vec![b'x'; size]);
    let (long, longest) = (sized(MB + 1), sized(MB));
    assert_eq!(world.apply(long), Err(Refusal::TooLarge));
    world.apply(longest).unwrap();
}

#[test]
fn an_inbox_takes_so_many_messages_and_so_many_from_one_sender() {
    let mut world = one_agent(Limits::NONE);
    let share = u64::from(limits::INBOX / limits::SHARES);
    let mut people: Vec<_> = (1..=limits::SHARES).map(|_| world.add_person()).collect();
    let last = people.pop().unwrap();
    // The first message came from the first person.
    let first = (Caller::FIRST, 1..share);
    for (caller, nonces) in iter::once(first).chain(people.iter().map(|it| (*it, 0..share))) {
        for nonce in nonces {
            world.apply_unchecked(message(from(caller, &world, nonce + 10), vec![]));
        }
        if Some(&caller) != people.last() {
            let more = message(from(caller, &world, 9), vec![]);
            assert_eq!(
                world.try_unchecked(more),
                Err(Refusal::NoRoom(Place::Agent(world.agent(1))))
            );
        }
    }
    let other = message(from(last, &world, 0), vec![]);
    assert_eq!(
        world.try_unchecked(other),
        Err(Refusal::NoRoom(Place::Agent(world.agent(1))))
    );
}

#[test]
fn all_senders_together_fill_an_inbox_only_so_far() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![]);
    let large = |request| message(request, vec![b'x'; MB]);
    let mut people: Vec<_> = (0..=limits::INBOX_BYTES / u64::try_from(MB).unwrap())
        .map(|_| world.add_person())
        .collect();
    let last = people.pop().unwrap();
    for caller in people {
        world.apply_unchecked(large(from(caller, &world, 50)));
    }
    let more = large(from(last, &world, 1));
    assert_eq!(
        world.try_unchecked(more),
        Err(Refusal::NoRoom(Place::Agent(world.agent(1))))
    );
}

#[test]
fn messages_without_room_wait_with_their_sender_and_arrive_in_order() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    world.finishes(2, vec![]);
    let large = |text: &str| Effect::Send {
        to: Recipient::Agent(id(2)),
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
        to: Recipient::Agent(id(2)),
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
    // The replies to those outside go last.
    world.passes(limits::REQUEST);
    assert_eq!(world.by_id(1).bytes, 0);
}

/// There may never be room, so waiting must cost next to nothing.
#[test]
fn a_message_that_waits_for_long_is_tried_once_a_minute() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    let second = world.agent(2);
    let full = Limits {
        bytes: world.by_id(2).budget.bytes,
        ..Limits::NONE
    };
    world.change(second, AgentChange::Limit(full)).unwrap();
    let send = Effect::Send {
        to: Recipient::Agent(second.id),
        text: b"are you there?".to_vec(),
    };
    world.finishes(1, vec![send]);
    let mut tries = 0;
    let end = world.time.after(limits::REQUEST);
    while let Some(time) = world.next_due().filter(|time| *time < end) {
        world.time = time;
        world.apply(Record::Tick).unwrap();
        tries += 1;
    }
    assert!((60..75).contains(&tries), "{tries}");
    let lift = AgentChange::Limit(Limits::NONE);
    world.change(second, lift).unwrap();
    world.passes(limits::NO_ROOM_LONG);
    assert_eq!(world.input(2).events.len(), 2);
}

/// A go ends after so many messages for the sake of the others, and not since there is no room.
#[test]
fn messages_that_waited_for_long_all_arrive_once_there_is_room() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    let second = world.agent(2);
    let full = Limits {
        bytes: world.by_id(2).budget.bytes,
        ..Limits::NONE
    };
    world.change(second, AgentChange::Limit(full)).unwrap();
    let send = |number: u32| Effect::Send {
        to: Recipient::Agent(second.id),
        text: number.to_string().into_bytes(),
    };
    world.finishes(1, (0..1_000).map(send).collect());
    for _ in 0..10 {
        world.passes(limits::NO_ROOM_LONG);
    }
    let lift = AgentChange::Limit(Limits::NONE);
    world.change(second, lift).unwrap();
    world.passes(limits::NO_ROOM_LONG);
    for _ in 0..10 {
        world.passes(limits::NO_ROOM);
    }
    let waiting = world.count(|part| matches!(part, Part::Outgoing(..)));
    assert_eq!(waiting, 0);
}

#[test]
fn a_message_that_waits_for_an_agent_that_ends_comes_back() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    let large = |first: u8| Effect::Send {
        to: Recipient::Agent(id(2)),
        text: [vec![first], vec![b'x'; MB - 1]].concat(),
    };
    world.finishes(1, (0..5).map(large).collect());
    let agent = world.agent(2);
    world.change(agent, AgentChange::End).unwrap();
    world.passes(limits::NO_ROOM);
    assert_eq!(
        world.input(1).events,
        [Event::Returned {
            to: Recipient::Agent(id(2))
        }]
    );
    world.finishes(1, vec![large(5)]);
    assert_eq!(
        world.input(1).events,
        [Event::Returned {
            to: Recipient::Agent(id(2))
        }]
    );
}

#[test]
fn a_message_sets_off_a_thousand_others_at_most() {
    let mut world = one_agent(Limits::NONE);
    let on = || Effect::Send {
        to: Recipient::Agent(id(1)),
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
