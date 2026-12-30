//! Limits and totals of agents: what an agent and all that it makes use counts at the agent.

use colossal_core::{
    AgentChange, Breach, Command, Effect, GatewayId, Limits, Millis, NewAgent, Outcome, Period,
    Place, Reason, Record, Refusal, Sending, Setup, Short, Within, limits, path,
};

use crate::boundaries::money;
use crate::by_hand::{answered, attempt, outcomes, set};
use crate::scripts::{HOME, TOP, booker, call, helper, name, new_agent, setup, to, world};
use crate::tree::{inside, own_boundary};
use crate::world::World;

/// Agent 1 has these limits. Helpers 2 and 3 are right inside it, helper 4 is the second's, and helper 5
/// in a boundary that the first made. Agent 6 is beside them.
fn family(limits: Limits) -> World {
    let mut world = with_limits(limits);
    let own = [own_boundary("own"), inside("own", helper(5))];
    world.finishes(1, [helper(2), helper(3)].into_iter().chain(own).collect());
    world.finishes(2, vec![helper(4)]);
    world.with_agent(6, "beside them")
}

fn with_limits(limits: Limits) -> World {
    let mut world = world(booker, Limits::NONE);
    let new = NewAgent {
        setup: with(limits),
        ..new_agent(1, "hello")
    };
    let boundary = HOME;
    world.command(Command::MakeAgent { boundary, new }).unwrap();
    world
}

fn with(limits: Limits) -> Setup {
    let program = setup("program").program;
    Setup { program, limits }
}

impl World {
    /// Agents inside, money spent, and money set aside.
    fn totals(&self, id: u64) -> (u64, u64, u64) {
        let budget = &self.by_id(id).budget;
        let all = budget.spending[2];
        (budget.agents, all.spent.0, all.held.0)
    }

    /// The agent's next step makes a call that may cost 5.
    fn calls(&mut self, id: u64) {
        let ask = call("it", Sending::Repeat, self.time);
        self.opens(id, vec![ask]);
    }

    fn lacks_money(&self, id: u64) -> Option<Short> {
        match outcomes(&self.input(id))[..] {
            [Outcome::NoMoney(short)] => Some(short),
            _ => None,
        }
    }
}

#[test]
fn what_helpers_use_counts_at_all_who_made_them() {
    let mut world = family(Limits::NONE);
    world.calls(3);
    world.calls(4);
    let totals = [1, 2, 3, 4, 6].map(|id| world.totals(id));
    let expected = [(4, 0, 10), (1, 0, 5), (0, 0, 5), (0, 0, 5), (0, 0, 0)];
    assert_eq!(totals, expected);
    let of_fourth = attempt(&world, 4, 1, 1, 0);
    world.settle(of_fourth, answered(3)).unwrap();
    let before = [1, 2].map(|id| (world.by_id(id).budget.bytes, world.by_id(id).bytes));
    world.finishes(4, vec![set("a", &"x".repeat(9_000))]);
    for (id, (inside, own)) in [1, 2].into_iter().zip(before) {
        assert!(world.by_id(id).budget.bytes > inside + 8_000);
        assert_eq!(world.by_id(id).bytes, own);
    }
    // It costs no less when it is gone.
    let fourth = world.agent(4);
    world.change(fourth, AgentChange::End).unwrap();
    assert_eq!([1, 2].map(|id| world.totals(id)), [(3, 3, 5), (0, 3, 0)]);
    world.passes(limits::HISTORY);
    assert_eq!(world.budget(Place::Agent(fourth)), None);
    assert_eq!(world.totals(2), (0, 3, 0));
    assert_eq!(world.by_id(2).budget.bytes, world.by_id(2).bytes);
}

#[test]
fn a_family_spends_no_more_than_its_first_maker_may() {
    let mut world = family(money(12));
    world.calls(3);
    world.calls(4);
    let mut world = world.with_message(1, "go on");
    world.calls(1);
    let level = Place::Agent(world.agent(1));
    let period = Period::All;
    assert_eq!(world.lacks_money(1), Some(Short { level, period }));
    // The others in the boundary have all of theirs.
    world.calls(6);
    assert_eq!(world.totals(6), (0, 0, 5));

    let first = world.agent(1);
    let more = AgentChange::Limit(money(15));
    world.change(first, more).unwrap();
    world.finishes(1, vec![]);
    let mut world = world.with_message(1, "once more");
    world.calls(1);
    assert_eq!(world.totals(1), (4, 0, 15));
}

#[test]
fn a_helper_may_have_less_than_its_maker() {
    let mut world = with_limits(money(20));
    let new = NewAgent {
        setup: with(money(4)),
        ..new_agent(2, "help")
    };
    let within = Within::Itself;
    world.finishes(1, vec![Effect::Make { within, new }, helper(3)]);
    world.calls(2);
    let level = Place::Agent(world.agent(2));
    let period = Period::All;
    assert_eq!(world.lacks_money(2), Some(Short { level, period }));
    world.calls(3);
    assert_eq!(world.totals(1), (2, 0, 5));
}

#[test]
fn a_crowd_of_helpers_stays_within_its_first_makers_limits() {
    let few = Limits {
        agents: 9,
        ..money(32)
    };
    let mut world = with_limits(few);
    let first = Place::Agent(world.agent(1));
    world.finishes(1, (10..13).map(helper).collect());
    for maker in 10..13 {
        let more = (0..3).map(|place| helper(maker * 10 + place));
        world.finishes(maker, more.collect());
    }
    // The last one could make no more, and none of its three were made.
    let reason = &world.failure(12, 1).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::TooManyAgents(first)));
    assert_eq!(world.totals(1).0, 9);
    let made: Vec<_> = (100..103).chain(110..113).collect();
    for helper in &made {
        world.calls(*helper);
    }
    assert_eq!(world.totals(1), (9, 0, 30));
    let mut world = world.with_message(1, "me too");
    world.calls(1);
    assert!(world.lacks_money(1).is_some_and(|it| it.level == first));
}

#[test]
fn a_family_stores_no_more_than_its_first_maker_may() {
    let small = Limits {
        bytes: 5_000,
        ..Limits::NONE
    };
    let mut world = family(small);
    let large = "x".repeat(3_000);
    world.finishes(3, vec![set("a", &large)]);
    world.finishes(4, vec![set("a", &large)]);
    let full = Reason::Broke(Breach::NoRoom(Place::Agent(world.agent(1))));
    assert_eq!(world.failure(4, 1).unwrap().reason, full);
    assert!(world.input(6).given.left.bytes > 5_000);
    let mut world = world.with_message(1, "what is left?");
    assert!(world.input(1).given.left.bytes < 1_500);
    // Whoever writes to it hears that too.
    let message = world.command(to(HOME, 1, vec![b'x'; 3_000]));
    assert_eq!(message, Err(Refusal::NoRoom(Place::Agent(world.agent(1)))));
}

#[test]
fn a_first_message_can_make_an_agent_with_limits() {
    let mut world = world(booker, Limits::NONE);
    let message = |text: &str, limits| Command::Message {
        boundary: HOME,
        name: name(1),
        text: text.into(),
        otherwise_make: Some(with(limits)),
    };
    world.command(message("one", money(4))).unwrap();
    // It is there now, so nothing else about it changes.
    world.command(message("two", money(40))).unwrap();
    assert_eq!(world.by_id(1).budget.limits, money(4));
    world.calls(1);
    assert!(world.lacks_money(1).is_some());
}

#[test]
fn an_ended_maker_is_counted_at_until_its_helpers_are_gone() {
    let mut world = with_limits(Limits::NONE);
    world.finishes(1, vec![helper(2)]);
    let [first, second] = [1, 2].map(|id| world.agent(id));
    let once = call("it", Sending::Once, world.time);
    world.opens(2, vec![once]);
    let attempt = attempt(&world, 2, 1, 1, 0);
    let gateway = GatewayId(1);
    world.apply(Record::Claim { attempt, gateway }).unwrap();
    world.change(first, AgentChange::End).unwrap();
    world.passes(limits::HISTORY);
    world.passes(limits::HISTORY);
    // Nobody knows yet what the call costs.
    let held = |world: &World, agent| {
        let budget = world.budget(Place::Agent(agent));
        budget.map(|budget| budget.spending[2].held.0)
    };
    assert_eq!([first, second].map(|it| held(&world, it)), [Some(5); 2]);
    world.settle(attempt, answered(5)).unwrap();
    // One after the other, since each looks again after an hour.
    world.passes(Millis(3_600_000));
    world.passes(Millis(3_600_000));
    assert_eq!([first, second].map(|it| held(&world, it)), [None; 2]);
    assert!(world.living().is_empty());
}

#[test]
fn a_place_is_found_by_the_names_around_it() {
    let mut world = family(Limits::NONE);
    let names = |world: &World, place| {
        let names = path(&world.state, place).unwrap()?;
        let names: Vec<_> = names.into_iter().map(|name| name.0).collect();
        Some(names.join("/"))
    };
    let agent = |world: &World, id| names(world, Place::Agent(world.agent(id)));
    assert_eq!(agent(&world, 5).unwrap(), "home/1/own/5");
    assert_eq!(agent(&world, 4).unwrap(), "home/1/2/4");
    assert_eq!(names(&world, Place::Boundary(TOP)).unwrap(), "");
    let last = Place::Agent(world.agent(6));
    assert_eq!(names(&world, last).unwrap(), "home/6");
    let end = AgentChange::End;
    world.change(world.agent(6), end).unwrap();
    world.passes(limits::HISTORY);
    assert_eq!(names(&world, last), None);
}
