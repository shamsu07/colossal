//! What another engine makes of a program anew, and of the turns that were open meanwhile.

use colossal_core::{
    AgentRef, Build, CodeVersion, Effect, Held, Limits, Reason, Record, Refusal, Reply, StuckCause,
    Time, Version, find_program, find_version, limits,
};

use crate::by_hand::{one_agent, outcomes, set};
use crate::replies::asked;
use crate::scripts::{HOME, PROGRAM, TOP, build};
use crate::world::World;

impl World {
    /// What all agents run.
    fn version(&self) -> (CodeVersion, Version) {
        let program = find_program(&self.state, HOME, &PROGRAM.into()).unwrap();
        let code = program.unwrap().1.current;
        let version = find_version(&self.state, HOME, code).unwrap();
        (code, version.unwrap().1)
    }

    fn rebuild(&mut self, code: CodeVersion, build: Build) -> Result<(), Refusal> {
        self.apply(Record::Rebuild {
            boundary: TOP,
            code,
            build,
        })
    }

    /// The first agent's open turn runs again and comes to something else.
    fn diverges(&mut self) -> AgentRef {
        let agent = self.agent(1);
        let (turn, step) = self.by_id(1).next_step();
        let cause = StuckCause::Diverged;
        self.apply(Record::Stuck {
            agent,
            turn,
            step,
            cause,
        })
        .unwrap();
        agent
    }
}

fn ask(world: &World) -> Effect {
    Effect::Ask {
        tag: "it".into(),
        deadline: Time(world.time.0 + 60_000),
        question: b"may I?".to_vec(),
        room: 10,
    }
}

#[test]
fn another_engine_replaces_what_the_last_one_made_of_a_version() {
    let mut world = one_agent(Limits::NONE);
    let (code, before) = world.version();
    assert_eq!((before.build, before.rebuilt), (build(0), 0));
    // Two leaders may say the same.
    for _ in 0..2 {
        world.rebuild(code, build(5)).unwrap();
        let (_, now) = world.version();
        assert_eq!((now.build, now.rebuilt), (build(5), 1));
    }
    world.rebuild(code, build(0)).unwrap();
    assert_eq!(world.version().1.rebuilt, 2);

    world.put_program(TOP, PROGRAM);
    world.passes(limits::VERSION);
    assert_eq!(world.rebuild(code, build(5)), Err(Refusal::NoVersion));
}

#[test]
fn a_turn_that_another_engine_runs_otherwise_ends_and_says_why() {
    let (mut world, request) = asked();
    let ask = ask(&world);
    world.opens(1, vec![ask, set("a", "b")]);
    let (code, _) = world.version();
    world.rebuild(code, build(5)).unwrap();
    world.answer_all();
    world.diverges();
    assert_eq!(world.failure(1, 2).unwrap().reason, Reason::OtherEngine);
    let failed = Reply::Failed(Reason::OtherEngine);
    assert_eq!(world.reply(request), Some(failed));
    // It isn't the code's fault, and what the step was for begins the next turn.
    assert_eq!((world.by_id(1).failed, world.by_id(1).held), (0, None));
    let input = world.input(1);
    assert_eq!((input.turn.0, outcomes(&input).len()), (3, 1));
}

#[test]
fn a_turn_that_went_on_with_the_other_engine_can_only_diverge_for_another_reason() {
    let mut world = one_agent(Limits::NONE);
    let first = ask(&world);
    world.opens(1, vec![first]);
    let (code, _) = world.version();
    world.rebuild(code, build(5)).unwrap();
    world.answer_all();
    let second = ask(&world);
    world.opens(1, vec![second]);
    world.answer_all();
    world.diverges();
    assert_eq!(world.by_id(1).held, Some(Held::Diverged));
    assert_eq!(world.failure(1, 1), None);
}

#[test]
fn a_turn_that_another_engine_began_runs_on_it_from_the_start() {
    let mut world = one_agent(Limits::NONE);
    let (code, _) = world.version();
    world.rebuild(code, build(5)).unwrap();
    let ask = ask(&world);
    world.opens(1, vec![ask]);
    world.answer_all();
    world.diverges();
    assert_eq!(world.by_id(1).held, Some(Held::Diverged));
}
