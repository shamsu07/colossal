//! What boundaries inside each other share, by 3.6 of the design.

use colossal_core::{
    BoundaryId, Breach, Door, Effect, Limits, Millis, Money, Outcome, Period, Place, Reason,
    Recipient, Refusal, Sending, Short,
};

use crate::by_hand::{answered, attempt, one_agent, outcomes, set};
use crate::scripts::{HOME, ROOM, TOP, call, helper, limit, make, unlock};
use crate::world::World;

const DAY: Millis = Millis(86_400_000);

/// Agent 1 in `HOME`, and agent 2 in `ROOM`, which is inside.
fn nested(home: Limits, room: Limits) -> World {
    let mut world = one_agent(home);
    world.command(limit(ROOM, room)).unwrap();
    world.command(make(2, ROOM, "help")).unwrap();
    world
}

fn calls(world: &mut World, id: u64) {
    let ask = call("it", Sending::Repeat, world.time);
    world.opens(id, vec![ask]);
}

fn no_money(level: BoundaryId, period: Period) -> [Outcome; 1] {
    let level = Place::Boundary(level);
    [Outcome::NoMoney(Short { level, period })]
}

pub(crate) fn money(limit: u64) -> Limits {
    Limits {
        all: Money(limit),
        ..Limits::NONE
    }
}

#[test]
fn money_that_is_set_aside_inside_is_missing_outside() {
    let mut world = nested(money(5), Limits::NONE);
    calls(&mut world, 2);
    for level in [ROOM, HOME, TOP] {
        assert_eq!(world.boundary(level).budget.spending[2].held, Money(5));
    }
    calls(&mut world, 1);
    assert_eq!(outcomes(&world.input(1)), no_money(HOME, Period::All));
}

#[test]
fn money_that_is_set_aside_outside_is_missing_inside() {
    let mut world = nested(money(5), Limits::NONE);
    calls(&mut world, 1);
    assert_eq!(world.boundary(ROOM).budget.spending[2].held, Money(0));
    calls(&mut world, 2);
    assert_eq!(outcomes(&world.input(2)), no_money(HOME, Period::All));
}

#[test]
fn an_inner_limit_leaves_the_rest_to_those_outside() {
    let mut world = nested(money(10), money(4));
    calls(&mut world, 2);
    assert_eq!(outcomes(&world.input(2)), no_money(ROOM, Period::All));
    calls(&mut world, 1);
    assert!(!world.by_id(1).is_ready());
}

#[test]
fn each_period_has_a_limit_of_its_own() {
    let five = Money(5);
    let cases = [
        (
            Period::Day,
            Limits {
                day: five,
                ..Limits::NONE
            },
        ),
        (
            Period::Month,
            Limits {
                month: five,
                ..Limits::NONE
            },
        ),
        (
            Period::All,
            Limits {
                all: five,
                ..Limits::NONE
            },
        ),
    ];
    for (period, limits) in cases {
        let mut world = one_agent(limits);
        calls(&mut world, 1);
        world
            .settle(attempt(&world, 1, 1, 1, 0), answered(5))
            .unwrap();
        calls(&mut world, 1);
        assert_eq!(outcomes(&world.input(1)), no_money(HOME, period));

        // The world begins on 26 December.
        for (days, is_new) in [(1, period == Period::Day), (6, period != Period::All)] {
            let mut world = world.clone();
            world.passes(Millis(days * DAY.0));
            calls(&mut world, 1);
            assert_eq!(!world.by_id(1).is_ready(), is_new, "{period:?}, {days}");
        }
    }
}

#[test]
fn agents_count_in_every_boundary_around_them() {
    let two = Limits {
        agents: 2,
        ..Limits::NONE
    };
    let mut world = nested(two, Limits::NONE);
    let counts = [ROOM, HOME, TOP].map(|level| world.boundary(level).budget.agents);
    assert_eq!(counts, [1, 2, 2]);
    world.finishes(1, vec![helper(3)]);
    let reason = &world.failure(1, 1).unwrap().reason;
    assert_eq!(
        *reason,
        Reason::Broke(Breach::TooManyAgents(Place::Boundary(HOME)))
    );

    let refused = world.command(make(3, ROOM, "hello"));
    assert_eq!(refused, Err(Refusal::TooManyAgents(Place::Boundary(HOME))));
}

#[test]
fn room_is_shared_like_money() {
    let small = Limits {
        bytes: 3_000,
        ..Limits::NONE
    };
    let mut world = nested(small, Limits::NONE);
    let large = "x".repeat(2_000);
    world.finishes(1, vec![set("a", &large)]);
    world.finishes(2, vec![set("a", &large)]);
    let reason = &world.failure(2, 1).unwrap().reason;
    let full = Place::Boundary(HOME);
    assert_eq!(*reason, Reason::Broke(Breach::NoRoom(full)));
}

#[test]
fn a_step_cannot_fill_its_boundary_through_another_agent() {
    let small = Limits {
        bytes: 2_600,
        ..Limits::NONE
    };
    let mut world = nested(small, Limits::NONE);
    let to = Place::Agent(world.agent(2));
    world.command(unlock(ROOM, Door::In(to))).unwrap();
    world.finishes(1, vec![]);
    world.finishes(2, vec![]);
    // The step uses up a long message, so its own agent is shorter after it than before.
    let mut world = world.with_message(1, &"x".repeat(1_500));
    let send = Effect::Send {
        to: Recipient::Agent(world.agent(2).id),
        text: vec![b'y'; 1_000],
    };
    world.finishes(1, vec![send, set("a", &"z".repeat(1_200))]);
    let reason = &world.failure(1, 2).unwrap().reason;
    let full = Place::Boundary(HOME);
    assert_eq!(*reason, Reason::Broke(Breach::NoRoom(full)));
}
