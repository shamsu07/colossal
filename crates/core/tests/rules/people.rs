//! What people outside may do, and where, by 3.7 of the design.

use colossal_core::{
    AgentChange, AgentRef, Attempt, BoundaryChange, BoundaryId, CallName, Caller, CodeVersion,
    Command, Decision, Denied, Digest, Door, EffectId, Evidence, Limits, Millis, Money, Name,
    Person, Place, RecordNumber, Refusal, Right, StepNumber, Time, TurnNumber, Verdict,
    find_person, limits, may,
};

use crate::by_hand::one_agent;
use crate::scripts::{
    HOME, PROGRAM, PROVIDER, ROOM, TOP, add_person, limit, make, provider, put_program, to, unlock,
};
use crate::tool_keys::{put_key, remove_key};
use crate::tree::{boundary as make_boundary, own_boundary};
use crate::world::World;

const NOBODY: AgentRef = AgentRef {
    id: colossal_core::AgentId(1),
    birth: RecordNumber(1),
};

/// Everything that can be asked for about one boundary, with the right that it takes.
fn about_boundary(id: BoundaryId, someone: Caller) -> Vec<(Right, Command)> {
    let boundary = id;
    let name = || Name::from(PROGRAM);
    let [version, no_program, taken] = [
        Command::UseVersion {
            boundary,
            name: name(),
            code: CodeVersion(1),
        },
        Command::RemoveProgram {
            boundary,
            name: name(),
        },
        Command::TakeProgram {
            boundary,
            name: name(),
            code: CodeVersion(1),
        },
    ];
    let [tool, no_tool] = [
        Command::PutTool {
            boundary,
            name: PROVIDER.into(),
            tool: provider(),
        },
        Command::RemoveTool {
            boundary,
            name: PROVIDER.into(),
        },
    ];
    let entrust = BoundaryChange::Entrust([RecordNumber(1), RecordNumber(2)]);
    vec![
        (Right::Read, Command::Look { boundary }),
        (Right::Write, to(id, 1, vec![])),
        (Right::Write, make(9, id, "hello")),
        (Right::Operate, change(id, BoundaryChange::Pause)),
        (Right::Operate, change(id, BoundaryChange::Resume)),
        (Right::Build, put_program(id, PROGRAM)),
        (Right::Build, version),
        (Right::Build, no_program),
        (Right::Build, taken),
        (Right::Build, make_boundary(id, "more")),
        (Right::Build, change(id, BoundaryChange::Delete)),
        (Right::Rule, limit(id, Limits::NONE)),
        (Right::Rule, unlock(id, Door::Among)),
        (Right::Rule, tool),
        (Right::Rule, no_tool),
        (Right::Rule, put_key(boundary, "key", 40)),
        (Right::Rule, remove_key(boundary, "key")),
        (Right::Rule, add_person(id, &[])),
        (Right::Rule, Command::RemovePerson { person: someone }),
        (Right::Rule, change(id, BoundaryChange::Show)),
        (Right::Rule, change(id, BoundaryChange::Hide)),
        (Right::Rule, change(id, entrust)),
    ]
}

/// The same about an agent.
fn about_agent(agent: AgentRef) -> Vec<(Right, Command)> {
    let change = |change| Command::Agent { agent, change };
    let effect = EffectId {
        turn: TurnNumber(1),
        step: StepNumber(0),
        place: 0,
    };
    let call = CallName { agent, effect };
    let answer = Command::Answer {
        question: call,
        text: vec![],
    };
    let settle = Command::Settle {
        attempt: Attempt { call, number: 1 },
        evidence: Evidence::Failed {
            cost: Money(0),
            pause: Millis(0),
        },
    };
    let decide = Command::Decide(Decision {
        call,
        digest: Digest([0; 32]),
        verdict: Verdict::No,
    });
    vec![
        (Right::Write, answer),
        (Right::Operate, change(AgentChange::Hold)),
        (Right::Operate, change(AgentChange::Resume)),
        (Right::Operate, change(AgentChange::EndTurn(TurnNumber(1)))),
        (Right::Operate, decide),
        (Right::Operate, settle),
        (Right::Build, change(AgentChange::Program(PROGRAM.into()))),
        (Right::Build, change(AgentChange::End)),
        (Right::Rule, change(AgentChange::Limit(Limits::NONE))),
    ]
}

fn commands(id: BoundaryId, agent: AgentRef, someone: Caller) -> Vec<(Right, Command)> {
    [about_boundary(id, someone), about_agent(agent)].concat()
}

/// Agent 1 in `HOME` and agent 2 in `ROOM`, which two people are in charge of.
fn private() -> (World, [Caller; 2]) {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    world.command(put_program(ROOM, PROGRAM)).unwrap();
    world.command(make(3, ROOM, "hello")).unwrap();
    let people = [(); 2].map(|()| world.add_person_with(ROOM, &Right::ALL));
    let entrust = BoundaryChange::Entrust(people.map(|it| it.number));
    world.command(change(ROOM, entrust)).unwrap();
    (world, people)
}

fn change(id: BoundaryId, change: BoundaryChange) -> Command {
    Command::Boundary { id, change }
}

fn reads(world: &World, caller: Caller, inside: BoundaryId) -> Result<(), Denied> {
    may(&world.state, caller, Right::Read, inside, world.time).unwrap()
}

#[test]
fn each_right_allows_only_its_own_commands() {
    let mut world = one_agent(Limits::NONE);
    let agent = world.agent(1);
    let someone = world.add_person_with(ROOM, &[]);
    for right in Right::ALL {
        let caller = world.add_person_with(TOP, &[right]);
        for (needed, command) in commands(HOME, agent, someone) {
            let refusal = world.clone().ask(caller, command.clone()).err();
            let is_denied = matches!(refusal, Some(Refusal::NoRight(_) | Refusal::Private));
            assert_eq!(is_denied, needed != right, "{right:?}: {command:?}");
        }
    }
}

#[test]
fn what_is_elsewhere_looks_as_if_it_were_not_there() {
    let mut world = one_agent(Limits::NONE);
    world.command(make(3, ROOM, "hello")).unwrap();
    let caller = world.add_person_with(ROOM, &Right::ALL);
    let missing = commands(BoundaryId(999), NOBODY, caller);
    let above = commands(HOME, world.agent(1), Caller::FIRST);
    for ((_, missing), (_, above)) in missing.into_iter().zip(above) {
        let refusal = world.ask(caller, above.clone()).unwrap_err();
        assert!(
            matches!(refusal, Refusal::NoBoundary | Refusal::NoAgent),
            "{above:?}: {refusal}"
        );
        if !matches!(missing, Command::RemovePerson { .. }) {
            assert_eq!(world.ask(caller, missing), Err(refusal));
        }
    }
    world.ask(caller, to(ROOM, 3, vec![])).unwrap();
}

/// What the wall's outer side does belongs to those around it.
#[test]
fn nobody_decides_about_the_boundary_they_are_at_home_in() {
    let mut world = one_agent(Limits::NONE);
    let caller = world.add_person();
    let entrust = BoundaryChange::Entrust([RecordNumber(1), RecordNumber(2)]);
    let changes = [
        BoundaryChange::Limit(Limits::NONE),
        BoundaryChange::Pause,
        BoundaryChange::Resume,
        BoundaryChange::Delete,
        entrust,
    ];
    for it in changes {
        let refused = world.ask(caller, change(HOME, it.clone()));
        assert_eq!(refused, Err(Refusal::NoBoundary), "{it:?}");
    }
    world
        .ask(caller, change(ROOM, BoundaryChange::Pause))
        .unwrap();
}

#[test]
fn a_key_that_was_taken_back_does_nothing_any_more() {
    let mut world = one_agent(Limits::NONE);
    let caller = world.add_person();
    let person = find_person(&world.state, caller).unwrap().unwrap();
    assert!(person.has_key(b"their key"));
    assert!(!person.has_key(b"another"));
    world.ask(caller, to(HOME, 1, vec![])).unwrap();
    world
        .command(Command::RemovePerson { person: caller })
        .unwrap();
    assert_eq!(find_person(&world.state, caller).unwrap(), None);
    for (_, command) in commands(HOME, world.agent(1), caller) {
        assert_eq!(world.ask(caller, command), Err(Refusal::NoPerson));
    }
    assert_eq!(reads(&world, caller, HOME), Err(Denied::NoPerson));
    let again = world.command(Command::RemovePerson { person: caller });
    assert_eq!(again, Err(Refusal::NoPerson));
}

#[test]
fn nobody_gives_or_takes_a_right_that_they_do_not_have() {
    let mut world = one_agent(Limits::NONE);
    let ruler = world.add_person_with(HOME, &[Right::Rule, Right::Read]);
    let writer = world.add_person_with(HOME, &[Right::Write]);
    let no_right = Err(Refusal::NoRight(Right::Write));
    let give = add_person(ROOM, &[Right::Read, Right::Write]);
    assert_eq!(world.ask(ruler, give), no_right);
    let take = Command::RemovePerson { person: writer };
    assert_eq!(world.ask(ruler, take), no_right);
    world.ask(ruler, add_person(ROOM, &[Right::Read])).unwrap();
}

/// So there is always someone who can give every right.
#[test]
fn nobody_takes_back_their_own_key() {
    let mut world = one_agent(Limits::NONE);
    let person = Caller::FIRST;
    let own = Command::RemovePerson { person };
    assert_eq!(world.ask(person, own.clone()), Err(Refusal::OwnKey));
    let other = world.add_person_with(TOP, &Right::ALL);
    world.ask(other, own).unwrap();
}

#[test]
fn a_boundary_takes_its_people_along() {
    let mut world = one_agent(Limits::NONE);
    let caller = world.add_person_with(ROOM, &Right::ALL);
    world.command(change(ROOM, BoundaryChange::Delete)).unwrap();
    world.passes(limits::HISTORY);
    world.passes(limits::HISTORY);
    assert_eq!(find_person(&world.state, caller).unwrap(), None);
}

#[test]
fn a_person_has_a_name_and_takes_room() {
    let mut world = one_agent(Limits::NONE);
    let named = |name: String| Command::AddPerson {
        boundary: HOME,
        person: Person {
            name: Name(name),
            key: Digest([1; 32]),
            rights: [].into(),
        },
    };
    let long = "x".repeat(limits::NAME + 1);
    for name in [String::new(), long] {
        assert_eq!(world.command(named(name)), Err(Refusal::BadName));
    }
    let bytes = world.boundary(HOME).budget.bytes;
    let limits = Limits {
        bytes,
        ..Limits::NONE
    };
    world.command(limit(HOME, limits)).unwrap();
    let full = Err(Refusal::NoRoom(Place::Boundary(HOME)));
    assert_eq!(world.command(named("me".into())), full);
}

#[test]
fn those_above_a_private_boundary_only_limit_stop_and_delete_it() {
    let (world, people) = private();
    for (_, command) in commands(ROOM, world.agent(3), people[0]) {
        let refusal = world.clone().ask(Caller::FIRST, command.clone()).err();
        match command {
            Command::Look { .. }
            | Command::Boundary {
                change: BoundaryChange::Entrust(_) | BoundaryChange::Resume,
                ..
            } => assert_eq!(refusal, Some(Refusal::WrongState), "{command:?}"),
            Command::Boundary {
                change: BoundaryChange::Limit(_) | BoundaryChange::Pause | BoundaryChange::Delete,
                ..
            } => assert_eq!(refusal, None, "{command:?}"),
            // Not even that there is such an agent.
            Command::Agent { .. }
            | Command::Answer { .. }
            | Command::Decide(_)
            | Command::Settle { .. } => {
                assert_eq!(refusal, Some(Refusal::NoAgent), "{command:?}");
            }
            _ => assert_eq!(refusal, Some(Refusal::Private), "{command:?}"),
        }
    }
    assert_eq!(reads(&world, Caller::FIRST, ROOM), Err(Denied::Private));
    assert_eq!(reads(&world, people[0], ROOM), Ok(()));
}

#[test]
fn a_boundary_is_read_from_above_only_while_it_is_shown_and_someone_says_they_look() {
    let (mut world, [one, _]) = private();
    let caller = Caller::FIRST;
    let look = Command::Look { boundary: ROOM };
    assert_eq!(world.ask(caller, look.clone()), Err(Refusal::WrongState));
    world.ask(one, change(ROOM, BoundaryChange::Show)).unwrap();
    assert_eq!(reads(&world, caller, ROOM), Err(Denied::Private));

    world.ask(caller, look.clone()).unwrap();
    assert_eq!(reads(&world, caller, ROOM), Ok(()));
    let other = world.add_person();
    assert_eq!(reads(&world, other, ROOM), Err(Denied::Private));
    let write = world.ask(caller, to(ROOM, 3, vec![]));
    assert_eq!(write, Err(Refusal::Private), "it is only shown");

    let full = Limits {
        bytes: world.boundary(ROOM).budget.bytes,
        ..Limits::NONE
    };
    let mut full_world = world.clone();
    full_world.command(limit(ROOM, full)).unwrap();
    let no_room = Err(Refusal::NoRoom(Place::Boundary(ROOM)));
    assert_eq!(full_world.ask(other, look.clone()), no_room);

    let end = Time(world.time.0 + limits::LOOK.0);
    let at = |time| may(&world.state, caller, Right::Read, ROOM, time).unwrap();
    assert_eq!(at(Time(end.0 - 1)), Ok(()));
    assert_eq!(at(end), Err(Denied::Private));

    world.ask(one, change(ROOM, BoundaryChange::Hide)).unwrap();
    assert_eq!(reads(&world, caller, ROOM), Err(Denied::Private));
    assert_eq!(world.ask(caller, look), Err(Refusal::WrongState));
}

#[test]
fn what_is_behind_a_private_wall_does_not_show() {
    let (mut world, [one, _]) = private();
    world.ask(one, make_boundary(ROOM, "inner")).unwrap();
    let inner = world.made_last();
    world.ask(one, make(4, inner, "hello")).unwrap();
    assert_eq!(reads(&world, one, inner), Ok(()));
    assert_eq!(reads(&world, Caller::FIRST, inner), Err(Denied::Nothing));
    let real = commands(inner, world.agent(4), one);
    let missing = commands(BoundaryId(999), NOBODY, one);
    for ((_, real), (_, missing)) in real.into_iter().zip(missing) {
        let refusal = world.ask(Caller::FIRST, real.clone()).unwrap_err();
        assert_eq!(world.ask(Caller::FIRST, missing), Err(refusal), "{real:?}");
    }
    world
        .ask(one, change(inner, BoundaryChange::Pause))
        .unwrap();
}

#[test]
fn only_two_people_with_every_right_can_be_in_charge() {
    let mut world = one_agent(Limits::NONE);
    let one = world.add_person_with(ROOM, &Right::ALL);
    let ruler = world.add_person_with(ROOM, &[Right::Rule]);
    let elsewhere = world.add_person();
    for other in [one, ruler, elsewhere] {
        let entrust = BoundaryChange::Entrust([one.number, other.number]);
        let refused = world.command(change(ROOM, entrust));
        assert_eq!(refused, Err(Refusal::NotInCharge));
    }
    for early in [BoundaryChange::Show, BoundaryChange::Hide] {
        let refused = world.command(change(ROOM, early));
        assert_eq!(refused, Err(Refusal::WrongState));
    }
    let two = world.add_person_with(ROOM, &Right::ALL);
    let entrust = change(ROOM, BoundaryChange::Entrust([one.number, two.number]));
    world.command(entrust.clone()).unwrap();
    assert_eq!(world.command(entrust), Err(Refusal::WrongState), "for good");
}

/// Whoever may read the agent may also read what it made.
#[test]
fn an_agent_hides_nothing_in_what_it_made() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![own_boundary("inside")]);
    let made = world.made_last();
    let entrust = BoundaryChange::Entrust([RecordNumber(1), RecordNumber(2)]);
    for command in [
        add_person(made, &[]),
        make_boundary(made, "inner"),
        change(made, entrust),
    ] {
        assert_eq!(
            world.command(command.clone()),
            Err(Refusal::MadeByAgent),
            "{command:?}"
        );
    }
    assert_eq!(reads(&world, Caller::FIRST, made), Ok(()));
}
