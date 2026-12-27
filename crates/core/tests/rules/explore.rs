//! Small worlds in which faults come in every order.

use std::collections::HashSet;

use colossal_core::{Limits, Money, Tool};

use crate::scripts::{
    PROVIDER, booker, picky, provider, racer, talker, thinker, world, world_with_money,
};
use crate::world::World;

/// Goes through every world that `start` can become with at most `faults` faults, and checks each
/// one, and that it comes to a good end once the faults stop.
fn explore(start: World, faults: u8) {
    let mut known = HashSet::from([(start.key(), faults)]);
    let mut open = vec![(start, faults)];
    while let Some((world, faults)) = open.pop() {
        let mut moves = world.moves();
        if moves.is_empty() {
            moves = world.late_moves();
        }
        if moves.is_empty() {
            world.check_end();
        }
        let harmless = moves.into_iter().map(|it| (it, faults));
        let harm = faults.checked_sub(1).map(|left| {
            let faults = world.faults().into_iter();
            faults.map(move |it| (it, left))
        });
        for (it, faults) in harmless.chain(harm.into_iter().flatten()) {
            let mut next = world.clone();
            next.make(it);
            if known.insert((next.key(), faults)) {
                open.push((next, faults));
            }
        }
    }
    println!("{} worlds", known.len());
}

/// One `once` call, with money for two.
fn booking() -> World {
    world_with_money(booker, Money(10)).with_agent(1, "trip")
}

/// The same, where a person has to agree to it.
fn agreed_booking() -> World {
    let mut world = world_with_money(booker, Money(10));
    let tool = Tool {
        ask_first: true,
        ..provider()
    };
    world.put_tool(PROVIDER, tool);
    world.with_agent(1, "trip")
}

/// One `repeat` call, with money for two attempts.
fn question() -> World {
    world_with_money(thinker, Money(10)).with_agent(1, "think")
}

/// Two calls at once, one of which is cancelled, and a timer that outlives the turn.
fn race() -> World {
    world_with_money(racer, Money(10)).with_agent(1, "race")
}

/// Two agents that write to each other, one of which waits for the reply inside its turn.
fn talk() -> World {
    let world = world(talker, Limits::NONE);
    world.with_agent(1, "go").with_agent(2, "hello")
}

/// Three messages, the second of which fails its turn.
fn bad_message() -> World {
    let world = world(picky, Limits::NONE).with_agent(1, "one");
    world.with_message(1, "bad").with_message(1, "two")
}

#[test]
fn a_booking_survives_three_faults_in_every_order() {
    explore(booking(), 3);
}

#[test]
fn a_booking_that_someone_agrees_to_survives_two_faults_in_every_order() {
    explore(agreed_booking(), 2);
}

#[test]
fn a_question_survives_two_faults_in_every_order() {
    explore(question(), 2);
}

#[test]
fn a_race_survives_a_fault_at_every_point() {
    explore(race(), 1);
}

#[test]
fn a_talk_survives_a_fault_at_every_point() {
    explore(talk(), 1);
}

#[test]
fn a_bad_message_survives_three_faults_in_every_order() {
    explore(bad_message(), 3);
}

#[test]
#[ignore = "takes a minute with --release"]
fn all_survive_up_to_six_faults_in_every_order() {
    explore(booking(), 6);
    explore(agreed_booking(), 4);
    explore(question(), 6);
    explore(bad_message(), 6);
    explore(race(), 4);
    explore(talk(), 2);
}
