//! Programs: who may run them, and when they can go.

use colossal_core::{
    AgentChange, AgentId, BoundaryId, Breach, CodeVersion, Command, Digest, Effect, Level, Limits,
    NewAgent, Reason, Record, Refusal, Reply, Sending, StepResult, Within, limits, program,
    program_text, reply,
};

use crate::by_hand::one_agent;
use crate::mail::from;
use crate::scripts::{CODE, HOME, ROOM, TOP, call};
use crate::world::World;

impl World {
    /// Adds a program, whose version is the number of the record.
    pub(crate) fn add_program(&mut self, boundary: BoundaryId) -> CodeVersion {
        self.command(add(boundary, b"let it run")).unwrap();
        CodeVersion(self.records)
    }

    fn users(&self, boundary: BoundaryId, code: CodeVersion) -> u64 {
        let (_, program) = program(&self.state, boundary, code).unwrap().unwrap();
        program.users
    }
}

fn add(boundary: BoundaryId, text: &[u8]) -> Command {
    Command::AddProgram {
        boundary,
        start: Digest([1; 32]),
        text: text.to_vec(),
    }
}

fn agent(id: u128, boundary: BoundaryId, code: CodeVersion) -> Command {
    let new = new(id, code);
    Command::MakeAgent { boundary, new }
}

fn new(id: u128, code: CodeVersion) -> NewAgent {
    NewAgent {
        id: AgentId(id),
        code,
        text: b"hello".to_vec(),
    }
}

#[test]
fn whoever_adds_a_program_learns_its_version_from_the_receipt() {
    let mut world = one_agent(Limits::NONE);
    let request = from(1, &world, 50);
    let command = add(HOME, b"let it run");
    world.apply(Record::Outside { request, command }).unwrap();
    let found = reply(&world.state, request.caller, request.id).unwrap();
    let (record, Reply::Done) = found.unwrap() else {
        panic!("not done");
    };
    let text = program_text(&world.state, HOME, CodeVersion(record.0));
    assert_eq!(text.unwrap(), Some(b"let it run".to_vec()));
    let (level, program) = program(&world.state, ROOM, CodeVersion(record.0))
        .unwrap()
        .unwrap();
    assert_eq!((level, program.start), (HOME, Digest([1; 32])));
}

#[test]
fn agents_run_the_programs_of_their_boundary_and_of_those_around_it() {
    let mut world = one_agent(Limits::NONE);
    let inner = world.add_program(ROOM);
    let outside = agent(2, HOME, inner);
    assert_eq!(world.command(outside), Err(Refusal::NoProgram));
    let nothing = agent(2, ROOM, CodeVersion(999));
    assert_eq!(world.command(nothing), Err(Refusal::NoProgram));
    let first = world.agent(1);
    let upgrade = AgentChange::Upgrade(inner);
    assert_eq!(world.change(first, upgrade), Err(Refusal::NoProgram));

    for (id, code) in [(2, inner), (3, CODE)] {
        let inside = agent(id, ROOM, code);
        world.command(inside).unwrap();
    }
    let mut failed = world.clone();
    let within = Within::Itself;
    let new = new(4, inner);
    failed.finishes(1, vec![Effect::Make { within, new }]);
    let broke = Reason::Broke(Breach::NoProgram);
    assert_eq!(failed.failure(1, 1).unwrap().reason, broke);
    assert_eq!(world.users(ROOM, inner), 1);
}

#[test]
fn a_program_stays_while_an_agent_runs_it() {
    let mut world = one_agent(Limits::NONE);
    let ask = call("model", Sending::Repeat, world.time);
    world.opens(1, vec![ask]);
    let (old, code) = (CODE, world.add_program(HOME));
    let remove = |boundary, code| Command::RemoveProgram { boundary, code };
    let agent = world.agent(1);
    world.change(agent, AgentChange::Upgrade(code)).unwrap();
    assert_eq!((world.users(HOME, old), world.users(HOME, code)), (1, 1));
    assert_eq!(world.command(remove(TOP, old)), Err(Refusal::ProgramInUse));
    let turn = world.by_id(1).turn;
    world.change(agent, AgentChange::EndTurn(turn)).unwrap();
    world.command(remove(TOP, old)).unwrap();
    assert_eq!(program_text(&world.state, TOP, old).unwrap(), None);

    assert_eq!(
        world.command(remove(HOME, code)),
        Err(Refusal::ProgramInUse)
    );
    assert_eq!(world.command(remove(ROOM, code)), Err(Refusal::NoProgram));
    world.change(agent, AgentChange::End).unwrap();
    world.command(remove(HOME, code)).unwrap();
    assert_eq!(world.command(remove(HOME, code)), Err(Refusal::NoProgram));
}

#[test]
fn a_program_counts_against_the_bytes_of_its_boundary() {
    let limits = Limits {
        bytes: 1_000,
        ..Limits::NONE
    };
    let mut world = one_agent(limits);
    let before = world.boundary(HOME).bytes;
    let large = add(ROOM, &[b' '; 900]);
    let refused = Refusal::NoRoom(Level::Boundary(HOME));
    assert_eq!(world.command(large), Err(refused));
    world.command(add(ROOM, &[b' '; 500])).unwrap();
    let code = CodeVersion(world.records);
    assert!(world.boundary(HOME).bytes >= before + 500);
    let boundary = ROOM;
    world
        .command(Command::RemoveProgram { boundary, code })
        .unwrap();
    assert_eq!(world.boundary(HOME).bytes, before);
}

#[test]
fn a_program_has_at_most_16_mb() {
    let mut world = one_agent(Limits::NONE);
    let most = usize::try_from(limits::PROGRAM).unwrap();
    let too_large = add(HOME, &vec![b' '; most + 1]);
    assert_eq!(world.command(too_large), Err(Refusal::TooLarge));
    world.command(add(HOME, &vec![b' '; most])).unwrap();
}

#[test]
fn a_step_that_ran_another_program_is_stale() {
    let mut world = one_agent(Limits::NONE);
    let code = world.add_program(HOME);
    let mut step = world.step(1, StepResult::Failed("oh no".to_owned()));
    step.given.code = code;
    let refused = world.apply(Record::Step(step.clone()));
    assert_eq!(refused, Err(Refusal::Stale));
    let agent = world.agent(1);
    world.change(agent, AgentChange::Upgrade(code)).unwrap();
    world.apply(Record::Step(step)).unwrap();
}
