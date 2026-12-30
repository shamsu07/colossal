//! Steps a second, by 3.6 of the design: over a limit, the next step comes later.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use colossal_core::testing::{Dice, expect_step, levels};
use colossal_core::{
    AgentChange, AgentRef, BoundaryId, Command, Effect, Limits, Millis, NewAgent, Place, Record,
    Refusal, Seed, Setup, StepResult, Task, Time, When, next_input, tasks,
};

use crate::by_hand::{one_agent, step_of};
use crate::scripts::{HOME, ROOM, TOP, done, helper, limit, new_agent, setup};
use crate::world::World;

fn a_second(steps: u64) -> Limits {
    Limits {
        steps: NonZeroU64::new(steps).unwrap(),
        ..Limits::NONE
    }
}

type Steps = Vec<(Time, AgentRef)>;

impl World {
    /// Makes an agent with this limit, and a message for it.
    fn makes(&mut self, id: u64, boundary: BoundaryId, limits: Limits) -> AgentRef {
        let program = setup("program").program;
        let new = NewAgent {
            setup: Setup { program, limits },
            ..new_agent(id, &format!("go, {id}"))
        };
        self.command(Command::MakeAgent { boundary, new }).unwrap();
        self.agent(id)
    }

    /// The agent's next step, which sets a timer that rings at once.
    fn loops(&self, agent: AgentRef) -> Record {
        let seed = Seed([0; 32]);
        let input = expect_step(next_input(&self.state, agent, self.time, seed));
        let (tag, at) = ("again".into(), self.time);
        Record::Step(step_of(input, done(vec![Effect::Timer { tag, at }])))
    }

    /// All agents run in loops for so long.
    fn runs(&mut self, seconds: u64) -> Steps {
        let end = self.time.after(Millis(1_000 * seconds));
        let mut steps = Vec::new();
        while self.time <= end {
            let ready = tasks(&self.state).find_map(|task| match task.unwrap() {
                Task::Step(agent) => Some(agent),
                _ => None,
            });
            if let Some(agent) = ready {
                steps.push((self.time, agent));
                self.apply(self.loops(agent)).unwrap();
            } else {
                self.time = self.time.max(self.next_due().unwrap());
                self.apply(Record::Tick).unwrap();
            }
        }
        steps
    }
}

fn count(steps: &Steps, agent: AgentRef) -> u64 {
    let own: Vec<_> = steps.iter().filter(|(_, it)| *it == agent).collect();
    length(&own)
}

fn length<T>(things: &[T]) -> u64 {
    u64::try_from(things.len()).unwrap()
}

#[test]
fn a_loop_goes_as_fast_as_the_nearest_limit_allows() {
    let cases = [
        (a_second(10), Limits::NONE, Limits::NONE),
        (Limits::NONE, a_second(10), a_second(500)),
        (a_second(500), a_second(20), a_second(10)),
    ];
    for (own, home, top) in cases {
        let mut world = one_agent(home);
        world.command(limit(TOP, top)).unwrap();
        let first = world.agent(1);
        world.change(first, AgentChange::End).unwrap();
        world.makes(2, HOME, own);
        let steps = world.runs(10);
        assert!((100..=110).contains(&steps.len()), "{}", steps.len());
    }
}

#[test]
fn a_loop_leaves_the_others_their_share() {
    let mut world = one_agent(a_second(10));
    let [first, second] = [world.agent(1), world.makes(2, HOME, Limits::NONE)];
    let steps = world.runs(10);
    assert!(count(&steps, first).abs_diff(count(&steps, second)) <= 1);
    // Someone who has little to do waits for no more than one step of each.
    let third = world.makes(3, HOME, Limits::NONE);
    let asked = world.time;
    let steps = world.runs(1);
    let (time, _) = steps.iter().find(|(_, agent)| *agent == third).unwrap();
    assert!(time.0 - asked.0 <= 300, "{asked:?}, {time:?}");
}

#[test]
fn a_crowd_waits_at_its_own_limit_and_not_in_the_way_of_others() {
    let mut world = one_agent(a_second(10));
    world.command(limit(ROOM, a_second(1))).unwrap();
    for id in 2..40 {
        world.makes(id, ROOM, Limits::NONE);
    }
    let steps = world.runs(20);
    let outside = count(&steps, world.agent(1));
    assert!(outside >= 170, "{outside}");
    assert!((20..=22).contains(&(length(&steps) - outside)));
}

/// Each has only one step to take, and still they don't all begin together.
#[test]
fn a_crowd_that_wakes_at_once_begins_one_after_the_other() {
    let mut world = one_agent(a_second(10));
    let agents: Vec<_> = (2..=40)
        .map(|id| world.makes(id, HOME, Limits::NONE))
        .collect();
    let ready = agents.iter().filter(|it| world.head(**it).is_ready());
    assert_eq!(ready.count(), 9, "the first agent has one as well");
    let times = agents.iter().filter_map(|it| match world.head(*it).next {
        Some(When::Later { time, .. }) => Some(time.0 - world.time.0),
        Some(When::Now) | None => None,
    });
    let expected: Vec<_> = (1..=30).map(|number| number * 100).collect();
    assert_eq!(times.collect::<Vec<_>>(), expected);
}

#[test]
fn what_helpers_do_counts_at_who_made_them() {
    let mut world = one_agent(Limits::NONE);
    world.does(1, done(vec![]));
    world.makes(2, HOME, a_second(5));
    world.does(2, done(vec![helper(3), helper(4)]));
    let steps = world.runs(10);
    assert_eq!(count(&steps, world.agent(2)), 0);
    assert!((48..=55).contains(&steps.len()), "{}", steps.len());
}

#[test]
fn another_limit_counts_for_the_steps_after_it() {
    let mut world = one_agent(a_second(1));
    assert!(world.runs(10).len() <= 11);
    world.command(limit(HOME, a_second(100))).unwrap();
    assert!(world.runs(10).len() >= 900);
    world.command(limit(HOME, a_second(1))).unwrap();
    assert!(world.runs(10).len() <= 12);
}

/// Those who are in line keep their times. Whoever comes after them has the new limit.
#[test]
fn nobody_new_waits_for_a_line_that_a_lower_limit_made() {
    let mut world = one_agent(a_second(1));
    for id in 2..30 {
        world.makes(id, HOME, Limits::NONE);
    }
    world.command(limit(HOME, a_second(100))).unwrap();
    let new = world.makes(30, HOME, Limits::NONE);
    assert!(world.head(new).is_ready());
    let last = world.by_id(29).next;
    assert!(
        matches!(last, Some(When::Later { time, .. }) if time > world.time.after(Millis(27_000)))
    );
}

/// What came while it ran is there already when its step is saved.
#[test]
fn a_step_that_leaves_something_to_do_does_not_lend_its_time() {
    let mut world = one_agent(a_second(1)).with_message(1, "more");
    let mut step = world.step(1, done(vec![]));
    step.events = 1;
    world.apply(Record::Step(step)).unwrap();
    assert!(!world.by_id(1).is_ready());
    world.passes(Millis(1_000));
    world.finishes(1, vec![]);
}

#[test]
fn a_step_that_ran_before_its_time_is_not_taken_in() {
    let mut world = one_agent(a_second(1));
    let agent = world.agent(1);
    let step = world.step(1, StepResult::Open(vec![]));
    world.change(agent, AgentChange::Hold).unwrap();
    assert_eq!(world.by_id(1).next, None);
    world.change(agent, AgentChange::Resume).unwrap();
    assert!(!world.by_id(1).is_ready());
    let step = Record::Step(step);
    assert_eq!(world.apply(step.clone()), Err(Refusal::NotYet));
    world.passes(Millis(1_000));
    world.apply(step).unwrap();
}

/// Every level that is limited has a bucket with one second's steps in it, which fills up again as fast
/// as the limit says. And however many are in line, each agent has its turn after one step of all others.
fn check_shares(world: &World, steps: &Steps, seconds: u64) {
    let around = |agent| levels(&world.state, Place::Agent(agent));
    let mut inside: BTreeMap<Place, Vec<AgentRef>> = BTreeMap::new();
    for agent in world.living() {
        for level in around(agent) {
            inside.entry(level).or_default().push(agent);
        }
    }
    let limits = inside
        .keys()
        .map(|level| (*level, world.budget(*level).unwrap().limits.steps));
    let limits = limits.filter(|(_, limit)| *limit != Limits::NONE.steps);
    let limits: BTreeMap<_, _> = limits.map(|(level, limit)| (level, limit.get())).collect();
    for (level, limit) in &limits {
        let full = 1_000 * limit;
        let (mut left, mut last) = (full, Time(0));
        for (time, _) in steps
            .iter()
            .filter(|(_, agent)| inside[level].contains(agent))
        {
            left = full.min(left + (time.0 - last.0) * limit);
            // Times are in whole milliseconds, so one may come a little early after a late one.
            assert!(
                left + limit >= 1_000,
                "{level} is over its limit at {time:?}"
            );
            left = left.saturating_sub(1_000);
            last = *time;
        }
    }
    for agent in world.living() {
        let limited = around(agent)
            .into_iter()
            .filter_map(|level| Some((level, limits.get(&level)?)));
        let round =
            limited.map(|(level, limit)| (length(&inside[&level]) * 1_000).div_ceil(*limit));
        let least = (seconds * 1_000 / round.sum::<u64>()).saturating_sub(2);
        let own = count(steps, agent);
        assert!(own >= least, "{agent}: {own} steps, and not {least}");
    }
}

/// In trees of any shape, no level passes its limit, and everyone gets their share.
#[test]
fn no_level_takes_too_many_steps_and_nobody_waits_for_ever() {
    for seed in 0..10 {
        let mut dice = Dice(seed);
        let mut world = one_agent(a_second(30));
        let any = |dice: &mut Dice| match dice.roll(3) {
            0 => Limits::NONE,
            _ => a_second(1 + dice.roll(20)),
        };
        world.command(limit(ROOM, any(&mut dice))).unwrap();
        for id in 2..10 {
            let boundary = dice.pick(&[HOME, ROOM]);
            let limits = any(&mut dice);
            world.makes(id, boundary, limits);
        }
        let steps = world.runs(5);
        check_shares(&world, &steps, 5);
    }
}
