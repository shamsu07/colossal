//! Programs: who gets which, how a new version reaches everyone, and when an old one goes.

use colossal_core::{
    AgentChange, AgentRef, BoundaryChange, BoundaryId, Breach, Caller, CodeVersion, Command,
    Digest, Effect, Key, Limits, Millis, NewAgent, Next, Place, Program, Reason, Record, Refusal,
    Reply, Right, Row, Section, Seed, Sending, StepResult, StuckCause, Time, Within, find_program,
    find_version, limits, next_input, offered_program, program_text, reply,
};

use crate::by_hand::{answered, attempt, one_agent, outcomes, set};
use crate::replies::asked;
use crate::scripts::{
    HOME, PROGRAM, ROOM, TOP, build, call, make, new_agent, put_program, request, setup,
};
use crate::world::World;

const DAY: Millis = Millis(86_400_000);

impl World {
    /// Brings a version, whose number is that of the record.
    pub(crate) fn put_program(&mut self, boundary: BoundaryId, name: &str) -> CodeVersion {
        let mut command = put_program(boundary, name);
        if let Command::PutProgram { text, .. } = &mut command {
            // The same text again would be the same version.
            text.extend(self.records.to_string().bytes());
        }
        self.command(command).unwrap();
        CodeVersion(self.records)
    }

    fn program(&self, boundary: BoundaryId, name: &str) -> Program {
        let found = find_program(&self.state, boundary, &name.into()).unwrap();
        found.unwrap().1
    }

    /// The version that this agent's next step runs.
    fn code(&self, agent: u64) -> CodeVersion {
        self.input(agent).given.code
    }

    fn has_version(&self, code: CodeVersion) -> bool {
        let version = find_version(&self.state, ROOM, code).unwrap();
        let mut texts = self.state.keys();
        let text =
            texts.any(|key| matches!(key, Key::Boundary(_, Section::Text(it)) if *it == code));
        assert_eq!(version.is_some(), text);
        text
    }

    fn outdated(&self, agent: AgentRef) -> Option<Record> {
        match next_input(&self.state, agent, self.time, Seed([0; 32])).unwrap() {
            Next::Outdated(turn, step) => Some(Record::Stuck {
                agent,
                turn,
                step,
                cause: StuckCause::Outdated,
            }),
            Next::Nothing | Next::Step(_) => None,
        }
    }
}

fn use_version(boundary: BoundaryId, name: &str, code: CodeVersion) -> Command {
    let name = name.into();
    Command::UseVersion {
        boundary,
        name,
        code,
    }
}

fn remove(boundary: BoundaryId, name: &str) -> Command {
    let name = name.into();
    Command::RemoveProgram { boundary, name }
}

fn new(id: u64, program: &str) -> NewAgent {
    NewAgent {
        setup: setup(program),
        ..new_agent(id, "hello")
    }
}

fn agent(id: u64, boundary: BoundaryId, program: &str) -> Command {
    let new = new(id, program);
    Command::MakeAgent { boundary, new }
}

/// Agent 1 asks a person in its first turn, who has 40 days.
fn asking() -> World {
    let mut world = one_agent(Limits::NONE);
    let ask = Effect::Ask {
        tag: "it".into(),
        deadline: Time(world.time.0 + 40 * DAY.0),
        question: b"may I?".to_vec(),
        room: 10,
    };
    world.opens(1, vec![ask, set("a", "b")]);
    world
}

fn days(count: u64) -> Millis {
    Millis(count * DAY.0)
}

#[test]
fn whoever_brings_a_program_learns_its_version_from_the_receipt() {
    let mut world = one_agent(Limits::NONE);
    let request = request(&world, 50);
    let command = Command::PutProgram {
        boundary: HOME,
        name: "mine".into(),
        build: build(1),
        text: b"let it run".to_vec(),
    };
    world.apply(Record::Outside { request, command }).unwrap();
    let found = reply(&world.state, request.caller, request.id).unwrap();
    let (record, Reply::Done) = found.unwrap() else {
        panic!("not done");
    };
    let code = CodeVersion(record.0);
    let text = program_text(&world.state, HOME, code);
    assert_eq!(text.unwrap(), Some(b"let it run".to_vec()));
    assert_eq!(world.program(ROOM, "mine").current, code);
    let (level, version) = find_version(&world.state, ROOM, code).unwrap().unwrap();
    assert_eq!((level, version.build), (HOME, build(1)));
}

#[test]
fn the_same_program_again_changes_nothing() {
    let mut world = one_agent(Limits::NONE);
    let put = |text: &str, engine| Command::PutProgram {
        boundary: HOME,
        name: "mine".into(),
        build: build(engine),
        text: text.into(),
    };
    world.command(put("one", 1)).unwrap();
    let first = world.program(HOME, "mine").current;
    let version = find_version(&world.state, HOME, first).unwrap().unwrap().1;
    assert_eq!(version.text, Digest::of(b"one"));
    let bytes = world.boundary(HOME).budget.bytes;
    world.command(put("one", 1)).unwrap();
    assert_eq!(world.program(HOME, "mine").current, first);
    assert_eq!(world.boundary(HOME).budget.bytes, bytes);

    // Other text, the first again although it isn't current, and the same from another engine.
    let mut last = first;
    for (text, engine) in [("two", 1), ("one", 1), ("one", 2)] {
        world.command(put(text, engine)).unwrap();
        let current = world.program(HOME, "mine").current;
        assert!(current > last);
        last = current;
    }
}

#[test]
fn an_agent_gets_the_program_of_the_nearest_boundary() {
    let mut world = one_agent(Limits::NONE);
    let inner = world.put_program(ROOM, "inner");
    for (boundary, program) in [(HOME, "inner"), (ROOM, "nothing")] {
        let made = world.command(agent(2, boundary, program));
        assert_eq!(made, Err(Refusal::NoProgram));
    }
    let change = AgentChange::Program("inner".into());
    let first = world.agent(1);
    assert_eq!(world.change(first, change), Err(Refusal::NoProgram));
    let mut failed = world.clone();
    let within = Within::Itself;
    let new = new(4, "inner");
    failed.finishes(1, vec![Effect::Make { within, new }]);
    let broke = Reason::Broke(Breach::NoProgram);
    assert_eq!(failed.failure(1, 1).unwrap().reason, broke);

    let nearer = world.put_program(ROOM, PROGRAM);
    world.command(agent(2, ROOM, "inner")).unwrap();
    world.command(agent(3, ROOM, PROGRAM)).unwrap();
    assert_eq!([world.code(2), world.code(3)], [inner, nearer]);
    assert_ne!(world.code(1), nearer);
    // Agent 1 has the outer one of that name, and keeps it.
    assert_eq!(world.program(ROOM, PROGRAM).agents, 1);
    assert_eq!(world.program(TOP, PROGRAM).agents, 1);
}

#[test]
fn a_new_version_reaches_all_agents_with_one_record() {
    let mut world = asking();
    let old = world.program(TOP, PROGRAM).current;
    for id in 2..6 {
        world.command(make(id, ROOM, "hello")).unwrap();
        assert_eq!(world.code(id), old);
    }
    let meanwhile = world.step(2, StepResult::Failed("oh no".to_owned()));
    let new = world.put_program(TOP, PROGRAM);
    for id in 2..6 {
        assert_eq!(world.code(id), new);
    }
    // A first step that ran the old one meanwhile runs again.
    assert_eq!(world.apply(Record::Step(meanwhile)), Err(Refusal::Stale));

    // The open turn ends on the version it began with.
    world.passes(days(1));
    world.answer_all();
    assert_eq!(world.code(1), old);
    world.finishes(1, vec![]);
    assert_eq!(world.with_message(1, "next").code(1), new);
}

#[test]
fn a_replaced_version_goes_after_14_days_also_under_an_open_turn() {
    let mut world = asking();
    let agent = world.agent(1);
    let old = world.program(TOP, PROGRAM).current;
    let new = world.put_program(TOP, PROGRAM);
    world.passes(Millis(days(14).0 - 1));
    assert!(world.has_version(old));
    let too_early = Record::Stuck {
        agent,
        turn: world.by_id(1).turn,
        step: world.by_id(1).next_step().1,
        cause: StuckCause::Outdated,
    };
    assert_eq!(world.apply(too_early), Err(Refusal::Stale));
    world.passes(Millis(1));
    assert!(!world.has_version(old));

    // The turn has nothing to do, so nobody notices.
    assert_eq!(world.outdated(agent), None);
    world.answer_all();
    let stuck = world.outdated(agent).unwrap();
    world.apply(stuck.clone()).unwrap();
    assert_eq!(world.failure(1, 1).unwrap().reason, Reason::Outdated);
    assert_eq!((world.by_id(1).failed, world.by_id(1).held), (0, None));
    // What it was for begins the next one.
    let input = world.input(1);
    assert_eq!((input.turn.0, input.given.code), (2, new));
    assert_eq!(outcomes(&input).len(), 1);
    assert_eq!(world.apply(stuck), Err(Refusal::Stale));
}

#[test]
fn whoever_asked_an_outdated_turn_hears_why_it_ended() {
    let (mut world, request) = asked();
    let ask = Effect::Ask {
        tag: "it".into(),
        deadline: Time(world.time.0 + 40 * DAY.0),
        question: vec![],
        room: 10,
    };
    world.opens(1, vec![ask]);
    world.put_program(TOP, PROGRAM);
    world.passes(days(14));
    world.answer_all();
    let stuck = world.outdated(world.agent(1)).unwrap();
    world.apply(stuck).unwrap();
    assert_eq!(world.reply(request), Some(Reply::Failed(Reason::Outdated)));
}

#[test]
fn an_earlier_version_can_be_current_again_and_then_stays() {
    let mut world = one_agent(Limits::NONE);
    let first = world.put_program(HOME, "it");
    let second = world.put_program(HOME, "it");
    world.passes(days(10));
    world.command(use_version(HOME, "it", first)).unwrap();
    assert_eq!(world.program(HOME, "it").current, first);
    // The first was to go on day 14, before it became current again. Now that is day 25.
    world.passes(days(1));
    world.command(use_version(HOME, "it", second)).unwrap();
    world.passes(days(3));
    assert!(world.has_version(first));
    world.command(use_version(HOME, "it", first)).unwrap();
    world.passes(days(1));
    assert!(world.has_version(first) && world.has_version(second));
    let third = world.put_program(HOME, "it");
    world.passes(days(13));
    assert!(world.has_version(first) && !world.has_version(second));
    world.passes(days(5));
    assert!(!world.has_version(first) && world.has_version(third));

    let other = world.put_program(HOME, "other");
    for (code, refusal) in [(first, Refusal::NoVersion), (other, Refusal::NoVersion)] {
        assert_eq!(world.command(use_version(HOME, "it", code)), Err(refusal));
    }
    let missing = world.command(use_version(HOME, "nothing", third));
    assert_eq!(missing, Err(Refusal::NoProgram));
    // It is current already, and stays so.
    world.command(use_version(HOME, "it", third)).unwrap();
    world.passes(days(14));
    assert!(world.has_version(third));
}

#[test]
fn a_program_stays_while_an_agent_has_it() {
    let mut world = one_agent(Limits::NONE);
    let ask = call("model", Sending::Repeat, world.time);
    world.opens(1, vec![ask]);
    let agent = world.agent(1);
    let old = world.program(TOP, PROGRAM).current;
    world.put_program(HOME, "new");
    assert_eq!(
        world.command(remove(TOP, PROGRAM)),
        Err(Refusal::ProgramInUse)
    );
    let change = AgentChange::Program("new".into());
    world.change(agent, change.clone()).unwrap();
    world.change(agent, change).unwrap();
    // The open turn goes on with what it began with.
    world.command(remove(TOP, PROGRAM)).unwrap();
    assert!(world.has_version(old));
    let made = world.command(make(2, HOME, "hello"));
    assert_eq!(made, Err(Refusal::NoProgram));

    let in_use = world.command(remove(HOME, "new"));
    assert_eq!(in_use, Err(Refusal::ProgramInUse));
    assert_eq!(world.command(remove(ROOM, "new")), Err(Refusal::NoProgram));
    world.change(agent, AgentChange::End).unwrap();
    world.command(remove(HOME, "new")).unwrap();
    assert_eq!(world.command(remove(HOME, "new")), Err(Refusal::NoProgram));
    world.passes(limits::VERSION);
    assert!(
        !world
            .state
            .values()
            .any(|row| matches!(row, Row::Version(_)))
    );
}

#[test]
fn a_program_counts_against_the_bytes_of_its_boundary() {
    let limits = Limits {
        bytes: 1_600,
        ..Limits::NONE
    };
    let mut world = one_agent(limits);
    let put = |size: usize| Command::PutProgram {
        boundary: ROOM,
        name: "it".into(),
        build: build(1),
        text: vec![b' '; size],
    };
    let before = world.boundary(HOME).budget.bytes;
    let refused = Refusal::NoRoom(Place::Boundary(HOME));
    assert_eq!(world.command(put(850)), Err(refused));
    world.command(put(500)).unwrap();
    assert!(world.boundary(HOME).budget.bytes >= before + 500);
    world.command(remove(ROOM, "it")).unwrap();
    world.passes(limits::VERSION);
    assert!(world.boundary(HOME).budget.bytes <= before);
}

#[test]
fn a_program_has_a_name_and_at_most_16_mb() {
    let mut world = one_agent(Limits::NONE);
    let most = usize::try_from(limits::PROGRAM).unwrap();
    let put = |name: &str, size| Command::PutProgram {
        boundary: HOME,
        name: name.into(),
        build: build(1),
        text: vec![b' '; size],
    };
    let nameless = world.command(put("", 1));
    assert_eq!(nameless, Err(Refusal::BadName));
    let too_large = world.command(put("it", most + 1));
    assert_eq!(too_large, Err(Refusal::TooLarge));
    world.command(put("it", most)).unwrap();
}

#[test]
fn a_step_that_ran_another_program_is_stale() {
    let mut world = one_agent(Limits::NONE);
    let code = world.put_program(HOME, "new");
    let mut step = world.step(1, StepResult::Failed("oh no".to_owned()));
    step.given.code = code;
    let refused = world.apply(Record::Step(step.clone()));
    assert_eq!(refused, Err(Refusal::Stale));
    let agent = world.agent(1);
    let change = AgentChange::Program("new".into());
    world.change(agent, change).unwrap();
    world.apply(Record::Step(step)).unwrap();
}

/// Agent 2 in `ROOM` with a program of its own, and two people in charge there.
fn private() -> (World, Caller) {
    let mut world = one_agent(Limits::NONE);
    world.put_program(ROOM, "own");
    let new = new(2, "own");
    let boundary = ROOM;
    world.command(Command::MakeAgent { boundary, new }).unwrap();
    let people = [(); 2].map(|()| world.add_person_with(ROOM, &Right::ALL));
    let change = BoundaryChange::Entrust(people.map(|it| it.number));
    world
        .command(Command::Boundary { id: ROOM, change })
        .unwrap();
    (world, people[0])
}

fn take(name: &str, code: CodeVersion) -> Command {
    let (boundary, name) = (ROOM, name.into());
    Command::TakeProgram {
        boundary,
        name,
        code,
    }
}

#[test]
fn nothing_from_around_a_private_boundary_runs_in_it() {
    let (mut world, inside) = private();
    let above = find_program(&world.state, ROOM, &PROGRAM.into()).unwrap();
    assert_eq!(above, None);
    let agent = world.agent(2);
    let change = AgentChange::Program(PROGRAM.into());
    let command = Command::Agent { agent, change };
    assert_eq!(world.ask(inside, command), Err(Refusal::NoProgram));
    let boundary = ROOM;
    let new = new(3, PROGRAM);
    let command = Command::MakeAgent { boundary, new };
    assert_eq!(world.ask(inside, command), Err(Refusal::NoProgram));
}

#[test]
fn a_private_boundary_takes_in_a_version_that_its_people_agreed_to() {
    let (mut world, inside) = private();
    let old = world.put_program(TOP, "shared");
    let offered = offered_program(&world.state, ROOM, &"shared".into()).unwrap();
    let (from, program) = offered.unwrap();
    assert_eq!((from.boundary, program.current), (TOP, old));
    let new = world.put_program(TOP, "shared");
    let late = world.ask(inside, take("shared", old));
    assert_eq!(
        late,
        Err(Refusal::NoVersion),
        "it changed since they looked"
    );
    world.ask(inside, take("shared", new)).unwrap();
    let own = CodeVersion(world.records);
    let (level, version) = find_version(&world.state, ROOM, own).unwrap().unwrap();
    assert_eq!((level, version.program), (ROOM, "shared".into()));
    let text = |boundary, code| program_text(&world.state, boundary, code).unwrap();
    assert_eq!(text(ROOM, own), text(TOP, new));
    assert_eq!(world.ask(inside, take("no", new)), Err(Refusal::NoProgram));

    let newest = world.put_program(TOP, "shared");
    assert_eq!(world.program(ROOM, "shared").current, own, "it waits");
    world.ask(inside, take("shared", newest)).unwrap();
    assert_ne!(world.program(ROOM, "shared").current, own);
}

#[test]
fn nobody_is_put_in_charge_over_code_from_outside() {
    let mut world = one_agent(Limits::NONE);
    world.command(make(2, ROOM, "hello")).unwrap();
    let people = [(); 2].map(|()| world.add_person_with(ROOM, &Right::ALL));
    let change = BoundaryChange::Entrust(people.map(|it| it.number));
    let entrust = Command::Boundary { id: ROOM, change };
    let refused = Err(Refusal::RunsOthersPrograms);
    assert_eq!(world.command(entrust.clone()), refused);
    let agent = world.agent(2);
    world.put_program(ROOM, "own");
    let own = AgentChange::Program("own".into());
    world.change(agent, own).unwrap();
    world.command(entrust).unwrap();
}

/// It was begun when that was allowed, and what it holds must not go on through other hands.
#[test]
fn a_turn_on_code_from_outside_ends_when_its_boundary_becomes_private() {
    let mut world = one_agent(Limits::NONE);
    world.command(make(2, ROOM, "hello")).unwrap();
    let ask = call("it", Sending::Repeat, world.time);
    world.opens(2, vec![ask]);
    let agent = world.agent(2);
    world.put_program(ROOM, PROGRAM);
    let own = AgentChange::Program(PROGRAM.into());
    world.change(agent, own).unwrap();
    assert_eq!(world.outdated(agent), None);
    let people = [(); 2].map(|()| world.add_person_with(ROOM, &Right::ALL));
    let change = BoundaryChange::Entrust(people.map(|it| it.number));
    world
        .command(Command::Boundary { id: ROOM, change })
        .unwrap();
    let sent = attempt(&world, 2, 1, 1, 0);
    world.settle(sent, answered(5)).unwrap();
    let stuck = world.outdated(agent).unwrap();
    world.apply(stuck).unwrap();
}
