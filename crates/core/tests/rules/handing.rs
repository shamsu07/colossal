//! Tools that go from a boundary to those inside, by 3.7 of the design and `boundaries.md`.

use colossal_core::{
    AgentChange, BoundaryChange, BoundaryId, Breach, Caller, Command, Effect, Limits, Line, Lock,
    Money, Name, NoCall, Outcome, Place, Price, Reason, Refusal, Right, Tool, ToolKey, find_tool,
    limits, named_tool, offered_tool,
};

use crate::by_hand::{attempt, failed, one_agent, outcomes};
use crate::scripts::{HOME, PROGRAM, PROVIDER, ROOM, TOP, helper, limit, make, put_program};
use crate::tools::{at, to};
use crate::tree::{inside, own_boundary};
use crate::world::World;

const TOOL: &str = "tool";

fn put(boundary: BoundaryId, name: &str, tool: Tool) -> Command {
    let name = name.into();
    Command::PutTool {
        boundary,
        name,
        tool,
    }
}

fn change(id: BoundaryId, change: BoundaryChange) -> Command {
    Command::Boundary { id, change }
}

fn hand(to: BoundaryId) -> Command {
    change(to, BoundaryChange::Hand(TOOL.into()))
}

fn take_back(from: BoundaryId) -> Command {
    change(from, BoundaryChange::TakeBack(TOOL.into()))
}

fn accept(id: BoundaryId, line: Line) -> Command {
    let tool = TOOL.into();
    change(id, BoundaryChange::Accept { tool, line })
}

fn hand_own(to: &str, tool: &str) -> Effect {
    Effect::Hand {
        to: to.into(),
        tool: tool.into(),
    }
}

impl World {
    /// Where the tool of an agent goes, and whose it is.
    fn tool_of(&self, agent: u64, address: &str) -> Result<BoundaryId, NoCall> {
        let name = TOOL.into();
        let found = find_tool(&self.state, self.agent(agent), address, Some(&name));
        found.unwrap().map(|found| found.owner)
    }

    fn offered(&self, id: BoundaryId) -> Result<Line, NoCall> {
        offered_tool(&self.state, id, &TOOL.into()).unwrap()
    }
}

const ONE: &str = "https://one.test/";
const TWO: &str = "https://two.test/";

/// Agent 1 in `HOME` and agent 2 in `ROOM`, and a tool in the outermost boundary.
fn world() -> World {
    let mut world = one_agent(Limits::NONE);
    world.command(make(2, ROOM, "hello")).unwrap();
    world.command(put(TOP, TOOL, at(ONE))).unwrap();
    world
}

/// The same, where two people are in charge of `ROOM`, of which this is one.
fn private() -> (World, Caller) {
    let mut world = world();
    world.command(put_program(ROOM, PROGRAM)).unwrap();
    let own = AgentChange::Program(PROGRAM.into());
    world.change(world.agent(2), own).unwrap();
    let inside = entrust(&mut world, ROOM);
    for id in [HOME, ROOM] {
        world.command(hand(id)).unwrap();
    }
    (world, inside)
}

/// Makes a boundary private, and returns one of the two people in charge.
fn entrust(world: &mut World, id: BoundaryId) -> Caller {
    let people = [(); 2].map(|()| world.add_person_with(id, &Right::ALL));
    let entrust = BoundaryChange::Entrust(people.map(|it| it.number));
    world.command(change(id, entrust)).unwrap();
    people[0]
}

#[test]
fn a_tool_goes_only_where_it_is_handed_at_each_wall() {
    let mut world = world();
    assert_eq!(world.tool_of(1, ONE), Err(NoCall::UnknownTool));
    assert_eq!(world.command(hand(ROOM)), Err(Refusal::NoTool), "not yet");
    world.command(hand(HOME)).unwrap();
    assert_eq!(world.tool_of(1, ONE), Ok(TOP));
    assert_eq!(world.tool_of(2, ONE), Err(NoCall::UnknownTool));
    world.command(hand(ROOM)).unwrap();
    assert_eq!(world.tool_of(2, ONE), Ok(TOP));
    assert_eq!(world.command(hand(TOP)), Err(Refusal::NoTool), "from where");
}

#[test]
fn what_is_taken_away_anywhere_is_gone_from_everything_below() {
    let mut world = world();
    for id in [HOME, ROOM] {
        world.command(hand(id)).unwrap();
    }
    world.opens(2, vec![Effect::Call(to(ONE))]);
    world.command(take_back(HOME)).unwrap();
    assert_eq!(world.command(take_back(HOME)), Err(Refusal::NoTool));
    assert_eq!(world.tool_of(2, ONE), Err(NoCall::UnknownTool));
    // The call is out, and may not go out again.
    let sent = attempt(&world, 2, 1, 1, 0);
    world.settle(sent, failed(0)).unwrap();
    world.passes(limits::NO_ROOM);
    let refused = Outcome::Refused(NoCall::UnknownTool);
    assert_eq!(outcomes(&world.input(2)), [refused]);
}

#[test]
fn a_tool_of_its_own_comes_before_one_that_was_handed() {
    let mut world = world();
    world.command(hand(HOME)).unwrap();
    world.command(put(HOME, TOOL, at(TWO))).unwrap();
    assert_eq!(world.tool_of(1, TWO), Ok(HOME));
    assert_eq!(world.tool_of(1, ONE), Err(NoCall::OtherAddress));
    let without_name = |address| find_tool(&world.state, world.agent(1), address, None);
    let found = without_name(TWO).unwrap().unwrap();
    assert_eq!((found.owner, found.name), (HOME, TOOL.into()));
    assert_eq!(without_name(ONE).unwrap(), Err(NoCall::NoTool));
}

#[test]
fn a_boundary_has_only_so_many_tools_however_it_got_them() {
    let mut world = world();
    // It has one already.
    for number in 1..limits::TOOLS {
        let command = put(HOME, &number.to_string(), at(TWO));
        world.apply_unchecked(world.commanded(command));
    }
    assert_eq!(world.command(hand(HOME)), Err(Refusal::TooManyTools));
    let gone = Command::RemoveTool {
        boundary: HOME,
        name: "1".into(),
    };
    world.command(gone).unwrap();
    world.command(hand(HOME)).unwrap();
    world.command(hand(HOME)).unwrap();
    let more = world.command(put(HOME, "1", at(TWO)));
    assert_eq!(more, Err(Refusal::TooManyTools));
}

#[test]
fn a_tool_that_is_handed_takes_room() {
    let mut world = world();
    let bytes = world.boundary(HOME).budget.bytes;
    let limits = Limits {
        bytes,
        ..Limits::NONE
    };
    world.command(limit(HOME, limits)).unwrap();
    let full = Err(Refusal::NoRoom(Place::Boundary(HOME)));
    assert_eq!(world.command(hand(HOME)), full);
}

#[test]
fn an_accepted_line_takes_room() {
    let (mut world, inside) = private();
    let bytes = world.boundary(ROOM).budget.bytes;
    let limits = Limits {
        bytes,
        ..Limits::NONE
    };
    world.command(limit(ROOM, limits)).unwrap();
    let line = world.offered(ROOM).unwrap();
    let full = Err(Refusal::NoRoom(Place::Boundary(ROOM)));
    assert_eq!(world.ask(inside, accept(ROOM, line)), full);
}

#[test]
fn people_bring_tools_of_their_own_only_where_all_around_them_allow_it() {
    let mut world = world();
    let caller = world.add_person_with(ROOM, &Right::ALL);
    let own = || put(ROOM, TOOL, at(TWO));
    let open = |id, lock| change(id, BoundaryChange::OwnTools(lock));
    assert_eq!(world.ask(caller, own()), Err(Refusal::NoOwnTools));
    world.command(open(ROOM, Lock::Open)).unwrap();
    assert_eq!(world.ask(caller, own()), Err(Refusal::NoOwnTools));
    world.command(open(HOME, Lock::Open)).unwrap();
    world.ask(caller, own()).unwrap();
    assert_eq!(world.tool_of(2, TWO), Ok(ROOM));
    assert_eq!(world.tool_of(1, TWO), Err(NoCall::UnknownTool), "not above");

    world.command(open(HOME, Lock::Shut)).unwrap();
    assert_eq!(world.tool_of(2, TWO), Err(NoCall::NotAllowed));
    // It is about who brought the tool, not about where it is.
    world.command(own()).unwrap();
    assert_eq!(world.tool_of(2, TWO), Ok(ROOM));
}

#[test]
fn a_private_boundary_uses_only_what_it_agreed_to() {
    let (mut world, inside) = private();
    assert_eq!(world.tool_of(2, ONE), Err(NoCall::NotAccepted));
    let line = world.offered(ROOM).unwrap();
    assert_eq!((line.owner, line.address.to_string()), (TOP, ONE.into()));
    let outside = world.ask(Caller::FIRST, accept(ROOM, line.clone()));
    assert_eq!(outside, Err(Refusal::Private));
    world.ask(inside, accept(ROOM, line)).unwrap();
    assert_eq!(world.tool_of(2, ONE), Ok(TOP));
}

#[test]
fn a_change_from_above_waits_until_the_inside_agrees() {
    let (mut world, inside) = private();
    let old = world.offered(ROOM).unwrap();
    world.ask(inside, accept(ROOM, old.clone())).unwrap();
    let new = Tool {
        key: Some(ToolKey {
            name: "another".into(),
            header: "x-api-key".into(),
        }),
        price: Price::Fixed(Money(1)),
        ..at(TWO)
    };
    world.command(put(TOP, TOOL, new.clone())).unwrap();
    // Its terms are those of whoever pays.
    let found = find_tool(&world.state, world.agent(2), ONE, Some(&TOOL.into()));
    let found = found.unwrap().unwrap();
    assert_eq!(
        found.tool,
        Tool {
            key: old.key.clone(),
            ..Tool {
                price: new.price,
                ..at(ONE)
            }
        }
    );
    assert_eq!(world.tool_of(2, TWO), Err(NoCall::OtherAddress));

    assert_eq!(
        world.ask(inside, accept(ROOM, old)),
        Err(Refusal::OtherTool)
    );
    let line = world.offered(ROOM).unwrap();
    assert_eq!((&line.address, &line.key), (&new.address, &new.key));
    world.ask(inside, accept(ROOM, line)).unwrap();
    assert_eq!(world.tool_of(2, TWO), Ok(TOP));
}

#[test]
fn a_tool_of_someone_else_needs_another_yes() {
    let (mut world, inside) = private();
    let line = world.offered(ROOM).unwrap();
    world.ask(inside, accept(ROOM, line)).unwrap();
    world.command(put(HOME, TOOL, at(ONE))).unwrap();
    assert_eq!(world.tool_of(1, ONE), Ok(HOME));
    assert_eq!(world.tool_of(2, ONE), Err(NoCall::NotAccepted));
    let line = world.offered(ROOM).unwrap();
    world.ask(inside, accept(ROOM, line)).unwrap();
    assert_eq!(world.tool_of(2, ONE), Ok(HOME));
}

#[test]
fn each_private_wall_on_the_way_agrees_for_itself() {
    let mut world = world();
    let outer = world.make_boundary(HOME);
    let inner = world.make_boundary(outer);
    let in_inner = entrust(&mut world, inner);
    let in_outer = entrust(&mut world, outer);
    for id in [HOME, outer] {
        world.command(hand(id)).unwrap();
    }
    world.ask(in_outer, hand(inner)).unwrap();
    let agree = |world: &mut World, people: &[(Caller, BoundaryId)]| {
        for (caller, id) in people {
            let line = world.offered(*id).unwrap();
            world.ask(*caller, accept(*id, line)).unwrap();
        }
    };
    let tool = |world: &World| {
        let found = named_tool(&world.state, inner, &TOOL.into()).unwrap();
        found.map(|found| (found.owner, found.tool.address.to_string()))
    };
    agree(&mut world, &[(in_outer, outer)]);
    assert_eq!(tool(&world), Err(NoCall::NotAccepted));
    agree(&mut world, &[(in_inner, inner)]);
    assert_eq!(tool(&world), Ok((TOP, ONE.into())));

    world.command(put(TOP, TOOL, at(TWO))).unwrap();
    agree(&mut world, &[(in_outer, outer)]);
    assert_eq!(tool(&world), Ok((TOP, ONE.into())), "the innermost decides");

    // Another owner, whom both agree to, and then the first one again, whom only the outer one does.
    world.command(put(HOME, TOOL, at(ONE))).unwrap();
    agree(&mut world, &[(in_outer, outer), (in_inner, inner)]);
    assert_eq!(tool(&world), Ok((HOME, ONE.into())));
    let (boundary, name) = (HOME, TOOL.into());
    world
        .command(Command::RemoveTool { boundary, name })
        .unwrap();
    agree(&mut world, &[(in_outer, outer)]);
    world.command(put(HOME, TOOL, at(ONE))).unwrap();
    assert_eq!(tool(&world), Err(NoCall::NotAccepted));
}

/// Taking away needs no yes, and what comes back needs one.
#[test]
fn a_private_boundary_can_lose_a_tool_at_any_time() {
    let (mut world, inside) = private();
    let line = world.offered(ROOM).unwrap();
    world.ask(inside, accept(ROOM, line)).unwrap();
    world.command(take_back(ROOM)).unwrap();
    assert_eq!(world.tool_of(2, ONE), Err(NoCall::UnknownTool));
    assert_eq!(world.offered(ROOM), Err(NoCall::UnknownTool));
    world.command(hand(ROOM)).unwrap();
    assert_eq!(world.tool_of(2, ONE), Err(NoCall::NotAccepted));
}

/// Nobody can say yes for the people who will be in charge.
#[test]
fn a_shared_boundary_agrees_to_nothing() {
    let mut world = world();
    world.command(hand(HOME)).unwrap();
    let line = world.offered(HOME).unwrap();
    let accepted = world.command(accept(HOME, line));
    assert_eq!(accepted, Err(Refusal::WrongState));
}

#[test]
fn what_an_agent_makes_has_only_the_tools_that_it_hands_down() {
    let mut world = world();
    let effects = vec![
        own_boundary("a"),
        inside("a", own_boundary("b")),
        inside("b", helper(5)),
    ];
    world.finishes(1, effects);
    let tool = |world: &World| {
        let provider: Name = PROVIDER.into();
        let found = find_tool(
            &world.state,
            world.agent(5),
            "https://provider.test/",
            Some(&provider),
        );
        found.unwrap().map(|found| found.owner)
    };
    assert_eq!(tool(&world), Err(NoCall::UnknownTool));

    for (text, refused) in [("b", hand_own("b", PROVIDER)), ("a", hand_own("a", TOOL))] {
        world = world.with_message(1, text);
        world.finishes(1, vec![refused]);
        assert_eq!(world.why_failed(1), &Reason::Broke(Breach::NoTool));
    }
    let mut world = world.with_message(1, "both");
    world.finishes(1, vec![hand_own("a", PROVIDER), hand_own("b", PROVIDER)]);
    assert_eq!(tool(&world), Ok(HOME));

    let mut world = world.with_message(1, "take back");
    let take = Effect::TakeBack {
        from: "a".into(),
        tool: PROVIDER.into(),
    };
    world.finishes(1, vec![take]);
    assert_eq!(tool(&world), Err(NoCall::UnknownTool));
}
