//! Calls and money, by 3.5 and 3.6 of the design.

use colossal_core::{
    AgentChange, Boundary, Command, Effect, Evidence, GatewayId, Key, Limits, Millis, Money,
    Outcome, Part, Period, Place, Record, Refusal, Sending, Short, Task,
};

use crate::by_hand::{again, answered, attempt, failed, one_agent, outcomes};
use crate::scripts::{HOME, TOP, call, limit};
use crate::world::World;

const HOUR: Millis = Millis(3_600_000);

fn all(money: u64) -> Limits {
    Limits {
        all: Money(money),
        ..Limits::NONE
    }
}

fn no_money(period: Period) -> Outcome {
    let level = Place::Boundary(HOME);
    Outcome::NoMoney(Short { level, period })
}

/// Spent and set aside, in this period.
fn counts(boundary: &Boundary, period: usize) -> (u64, u64) {
    let tally = boundary.budget.spending[period];
    (tally.spent.0, tally.held.0)
}

/// An agent whose first step calls, and which has a second agent beside it.
fn calling(limits: Limits, sending: Sending) -> World {
    let mut world = one_agent(limits).with_agent(2, "me too");
    let ask = call("it", sending, world.time);
    world.opens(1, vec![ask]);
    world
}

#[test]
fn a_lost_answer_counts_as_paid_and_the_last_money_goes_out_once() {
    let mut world = calling(all(5), Sending::Repeat);
    let first = attempt(&world, 1, 1, 1, 0);
    let too = call("me too", Sending::Repeat, world.time);
    world.opens(2, vec![too]);
    assert_eq!(outcomes(&world.input(2)), [no_money(Period::All)]);

    world.settle(first, Evidence::Lost).unwrap();
    assert_eq!(outcomes(&world.input(1)), [no_money(Period::All)]);
    assert_eq!(counts(world.boundary(HOME), 2), (5, 0));
    assert_eq!(counts(world.boundary(TOP), 2), (5, 0));
    assert_eq!(world.settle(first, answered(5)), Err(Refusal::NoAttempt));
}

#[test]
fn a_second_attempt_owes_its_own_money_and_the_wait_ends_once() {
    let mut world = calling(all(10), Sending::Repeat);
    let first = attempt(&world, 1, 1, 1, 0);
    world.settle(first, Evidence::Lost).unwrap();
    let second = again(first);
    assert!(world.has_task(&Task::Send(second)));
    assert_eq!(counts(world.boundary(HOME), 2), (5, 5));

    // Past midnight and the deadline, and then both bills come twice.
    world.passes(Millis(600_000));
    assert_eq!(outcomes(&world.input(1)), [Outcome::TimedOut]);
    assert!(world.has_task(&Task::Stop(second)));
    world.finishes(1, vec![]);
    assert_eq!(world.settle(first, answered(5)), Err(Refusal::NoAttempt));
    world.settle(second, answered(5)).unwrap();
    assert_eq!(world.settle(second, answered(5)), Err(Refusal::NoAttempt));
    assert_eq!(counts(world.boundary(HOME), 2), (10, 0));
    assert!(!world.by_id(1).is_ready());
}

#[test]
fn an_attempt_counts_in_the_day_in_which_its_money_was_set_aside() {
    let day = Limits {
        day: Money(5),
        ..Limits::NONE
    };
    let mut world = calling(day, Sending::Repeat);
    let first = attempt(&world, 1, 1, 1, 0);
    // The world begins a minute before midnight.
    world.passes(Millis(120_000));
    let tomorrow = call("tomorrow", Sending::Repeat, world.time);
    world.opens(2, vec![tomorrow]);
    assert_eq!(counts(world.boundary(HOME), 0), (0, 5));
    world.settle(first, answered(3)).unwrap();
    assert_eq!(counts(world.boundary(HOME), 0), (0, 5));
    assert_eq!(counts(world.boundary(HOME), 1), (3, 5));

    let more = call("more", Sending::Repeat, world.time);
    world.opens(1, vec![more]);
    assert_eq!(outcomes(&world.input(1)), [no_money(Period::Day)]);
}

#[test]
fn what_an_answer_did_not_cost_comes_back() {
    let mut world = calling(all(5), Sending::Repeat);
    assert_eq!(world.input(2).given.left.money, Money(0));
    world
        .settle(attempt(&world, 1, 1, 1, 0), answered(1))
        .unwrap();
    assert_eq!(counts(world.boundary(HOME), 2), (1, 0));
    assert_eq!(world.input(2).given.left.money, Money(4));
}

#[test]
fn a_provider_that_charges_more_than_the_worst_case_uses_up_the_limit() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "me too");
    let ask = call("it", Sending::Repeat, world.time);
    world.opens(1, vec![ask]);
    world
        .settle(attempt(&world, 1, 1, 1, 0), answered(9))
        .unwrap();
    assert_eq!(counts(world.boundary(HOME), 2), (9, 0));
    let too = call("me too", Sending::Repeat, world.time);
    let step = world.step(2, colossal_core::StepResult::Open(vec![too]));
    // Set only now, because the bench checks that no limit is passed.
    let limits = all(13);
    world.command(limit(HOME, limits)).unwrap();
    world.apply(Record::Step(step)).unwrap();
    assert_eq!(outcomes(&world.input(2)), [no_money(Period::All)]);
}

#[test]
fn faults_are_tried_again_after_longer_and_longer_pauses() {
    let mut world = calling(all(100), Sending::Keyed);
    let mut attempt = attempt(&world, 1, 1, 1, 0);
    for seconds in [1, 2, 4, 8] {
        world.settle(attempt, failed(0)).unwrap();
        world.passes(Millis(seconds * 1_000 - 1));
        assert!(!world.has_task(&Task::Send(again(attempt))));
        world.passes(Millis(1));
        attempt = again(attempt);
        assert!(world.has_task(&Task::Send(attempt)));
    }
    let pause = Evidence::Failed {
        cost: Money(0),
        pause: Millis(90_000),
    };
    world.settle(attempt, pause).unwrap();
    world.passes(Millis(89_999));
    assert!(!world.has_task(&Task::Send(again(attempt))));
}

#[test]
fn a_provider_that_always_cuts_off_is_paid_less_and_less_often() {
    let mut world = calling(all(1_000), Sending::Repeat);
    let start = world.time;
    let mut last = attempt(&world, 1, 1, 1, 0);
    let mut sent = vec![0];
    while !world.by_id(1).is_ready() {
        world.settle(last, Evidence::Lost).unwrap();
        last = again(last);
        while !world.has_task(&Task::Send(last)) && !world.by_id(1).is_ready() {
            world.time = world.next_due().unwrap();
            world.apply(Record::Tick).unwrap();
        }
        if world.has_task(&Task::Send(last)) {
            sent.push((world.time.0 - start.0) / 1_000);
        }
    }
    // The second goes out at once, since a new leader may be all that happened to the first.
    let minutes = (62..600).step_by(60);
    let seconds: Vec<u64> = [0, 0, 2, 6, 14, 30].into_iter().chain(minutes).collect();
    assert_eq!(sent, seconds);
    assert_eq!(outcomes(&world.input(1)), [Outcome::TimedOut]);
    assert_eq!(counts(world.boundary(HOME), 2), (15 * 5, 0));
}

#[test]
fn a_once_call_leaves_only_after_one_gateway_has_claimed_it() {
    let mut world = calling(all(5), Sending::Once);
    let only = attempt(&world, 1, 1, 1, 0);
    assert!(world.has_task(&Task::Claim(only)) && !world.has_task(&Task::Send(only)));
    assert_eq!(world.settle(only, answered(5)), Err(Refusal::WrongState));
    let claim = |gateway| Record::Claim {
        attempt: only,
        gateway: GatewayId(gateway),
    };
    world.apply(claim(1)).unwrap();
    assert!(world.has_task(&Task::Send(only)));
    assert_eq!(world.apply(claim(2)), Err(Refusal::WrongState));
}

#[test]
fn a_look_up_counts_only_when_the_sender_is_gone() {
    let mut world = calling(all(5), Sending::Once);
    let only = attempt(&world, 1, 1, 1, 0);
    let gateway = GatewayId(1);
    let nothing = || Evidence::NotDone { cost: Money(0) };
    world
        .apply(Record::Claim {
            attempt: only,
            gateway,
        })
        .unwrap();
    assert_eq!(world.settle(only, nothing()), Err(Refusal::WrongState));
    world.settle(only, Evidence::Lost).unwrap();
    assert_eq!(counts(world.boundary(HOME), 2), (0, 5));
    assert!(!world.by_id(1).is_ready());
    world.settle(only, nothing()).unwrap();
    assert_eq!(outcomes(&world.input(1)), [Outcome::Failed]);
    assert_eq!(counts(world.boundary(HOME), 2), (0, 0));
}

#[test]
fn a_deadline_ends_the_wait_and_leaves_an_unknown_call_to_be_settled() {
    let mut world = calling(all(5), Sending::Once);
    let only = attempt(&world, 1, 1, 1, 0);
    let gateway = GatewayId(1);
    world
        .apply(Record::Claim {
            attempt: only,
            gateway,
        })
        .unwrap();
    world.settle(only, Evidence::Lost).unwrap();
    world.passes(Millis(600_000));
    assert_eq!(outcomes(&world.input(1)), [Outcome::Unknown]);
    world.finishes(1, vec![]);
    assert_eq!(counts(world.boundary(HOME), 2), (0, 5));
    world.settle(only, answered(5)).unwrap();
    assert_eq!(counts(world.boundary(HOME), 2), (5, 0));
    assert!(!world.by_id(1).is_ready());
}

#[test]
fn a_call_that_was_not_claimed_yet_never_leaves_once_it_is_cancelled() {
    let mut world = calling(all(5), Sending::Once);
    let only = attempt(&world, 1, 1, 1, 0);
    let mut world = {
        let agent = world.agent(1);
        let turn = world.by_id(1).turn;
        world.change(agent, AgentChange::EndTurn(turn)).unwrap();
        world.with_message(1, "stop")
    };
    let cancel = Effect::Cancel { tag: "it".into() };
    world.finishes(1, vec![cancel]);
    assert_eq!(counts(world.boundary(HOME), 2), (0, 0));
    let gateway = GatewayId(1);
    let claim = Record::Claim {
        attempt: only,
        gateway,
    };
    assert_eq!(world.apply(claim), Err(Refusal::NoAttempt));
}

#[test]
fn a_late_answer_reaches_nobody_at_the_same_address() {
    let mut world = calling(all(100), Sending::Repeat);
    let old = attempt(&world, 1, 1, 1, 0);
    let agent = world.agent(1);
    world.change(agent, AgentChange::End).unwrap();
    world.passes(Millis(1));
    let mut world = world.with_agent(1, "I am new");
    let ask = call("it", Sending::Repeat, world.time);
    world.opens(1, vec![ask]);
    world.settle(old, answered(5)).unwrap();
    assert!(!world.by_id(1).is_ready());
    assert_eq!(counts(world.boundary(HOME), 2), (5, 5));
    world.passes(HOUR);
}

#[test]
fn a_person_settles_only_a_call_that_nobody_else_can_tell_about() {
    let mut world = calling(Limits::NONE, Sending::Once);
    let booking = attempt(&world, 1, 1, 1, 0);
    let settle = |evidence| Command::Settle {
        attempt: booking,
        evidence,
    };
    let refused = Err(Refusal::WrongState);
    assert_eq!(world.command(settle(answered(5))), refused);
    let gateway = GatewayId(1);
    let attempt = booking;
    world.apply(Record::Claim { attempt, gateway }).unwrap();
    assert_eq!(world.command(settle(answered(5))), refused);
    world.settle(booking, Evidence::Lost).unwrap();
    world.command(settle(answered(5))).unwrap();
    assert_eq!(
        outcomes(&world.input(1)),
        [Outcome::Answered(b"yes".to_vec())]
    );
}

#[test]
fn an_open_turn_keeps_its_longest_request_and_no_other() {
    /// The steps of the turn whose requests are there.
    fn kept(world: &World) -> Vec<u32> {
        let requests = world.state.keys().filter_map(|key| match key {
            Key::Agent(_, Part::Request(effect)) => Some(effect.step.0),
            _ => None,
        });
        requests.collect()
    }

    let mut world = one_agent(Limits::NONE);
    for (step, tag, longest) in [(1, "a tool", 1), (2, "a model", 2), (3, "tool", 2)] {
        let ask = call(tag, Sending::Repeat, world.time);
        world.opens(1, vec![ask]);
        let asked = attempt(&world, 1, 1, step, 0);
        world.settle(asked, answered(5)).unwrap();
        assert_eq!(kept(&world), [longest]);
    }
    let ask = call("a model again", Sending::Repeat, world.time);
    world.opens(1, vec![ask]);
    let asked = attempt(&world, 1, 1, 4, 0);
    world.passes(Millis(600_000));
    world.finishes(1, vec![]);
    assert_eq!(kept(&world), [4], "its call isn't settled");
    world.settle(asked, answered(5)).unwrap();
    assert_eq!(kept(&world), [0; 0]);
}
