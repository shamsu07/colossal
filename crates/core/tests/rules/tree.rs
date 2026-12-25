//! The tree of boundaries and agents: what is inside what, and how it stops and goes.

use colossal_core::{
    AgentChange, AgentId, Attempt, BoundaryChange, BoundaryId, Breach, CallState, Command, Due,
    Effect, Evidence, GatewayId, Key, Life, Limits, Millis, Money, Prefix, Reason, Record,
    RecordNumber, Refusal, Reply, Section, Sending, StepResult, Task, Within, limits, reply,
};

use crate::by_hand::{again, answered, attempt, failed, one_agent, set, without_clock};
use crate::scripts::{HOME, ROOM, TOP, call, helper, make, new_boundary, request};
use crate::state::State;
use crate::world::World;

impl World {
    /// Someone makes a boundary inside another.
    pub(crate) fn make_boundary(&mut self, parent: BoundaryId) -> BoundaryId {
        let new = new_boundary(Limits::NONE);
        self.command(Command::MakeBoundary { parent, new }).unwrap();
        self.made_last()
    }

    /// The boundary with the highest id.
    pub(crate) fn made_last(&self) -> BoundaryId {
        let last = self.state.keys().rev().find_map(|key| match key {
            Key::Boundary(id, Section::Head) => Some(*id),
            _ => None,
        });
        last.unwrap()
    }

    pub(crate) fn change_boundary(
        &mut self,
        id: BoundaryId,
        change: BoundaryChange,
    ) -> Result<(), Refusal> {
        self.command(Command::Boundary { id, change })
    }

    /// The boundary that the last record made as its `place`th effect.
    fn id_of(&self, place: u16) -> BoundaryId {
        BoundaryId::made_by(RecordNumber(self.records), place)
    }

    fn why_failed(&self, id: u128) -> &Reason {
        &self.failure(id, self.by_id(id).turn.0).unwrap().reason
    }
}

/// An effect that makes a boundary right inside its maker.
fn own_boundary(name: &str) -> Effect {
    Effect::MakeBoundary {
        name: name.into(),
        within: Within::Itself,
        limits: Limits::NONE,
    }
}

/// Puts a helper into a boundary that its maker made.
fn inside(name: &str, effect: Effect) -> Effect {
    let within = Within::Boundary(name.into());
    match effect {
        Effect::Make { new, .. } => Effect::Make { within, new },
        Effect::MakeBoundary { name, limits, .. } => Effect::MakeBoundary {
            name,
            within,
            limits,
        },
        other => other,
    }
}

#[test]
fn there_is_one_outermost_boundary_for_good() {
    let mut world = one_agent(Limits::NONE);
    let begin = Command::Begin(new_boundary(Limits::NONE));
    assert_eq!(world.command(begin), Err(Refusal::HasBegun));
    let delete = world.change_boundary(TOP, BoundaryChange::Delete);
    assert_eq!(delete, Err(Refusal::WrongState));
    assert_eq!(world.boundary(TOP).parent, None);
}

#[test]
fn the_id_of_a_boundary_comes_from_its_record_and_never_again() {
    let mut world = one_agent(Limits::NONE);
    let first = world.make_boundary(HOME);
    assert_eq!(first, world.id_of(0));
    assert_eq!(world.boundary(first).parent, Some(HOME));
    world
        .change_boundary(first, BoundaryChange::Delete)
        .unwrap();
    world.passes(Millis(0));
    assert!(
        !world
            .state
            .contains_key(&Key::Boundary(first, Section::Head))
    );
    assert!(world.make_boundary(HOME) > first);
    // Two of one step differ as well.
    world.finishes(1, vec![own_boundary("a"), own_boundary("b")]);
    assert_eq!(world.boundary(world.id_of(0)).maker, Some(world.agent(1)));
    assert_eq!(world.boundary(world.id_of(1)).maker, Some(world.agent(1)));
}

#[test]
fn people_nest_boundaries_only_so_deep() {
    let mut world = one_agent(Limits::NONE);
    let missing = Command::MakeBoundary {
        parent: BoundaryId(99),
        new: new_boundary(Limits::NONE),
    };
    assert_eq!(world.command(missing), Err(Refusal::NoBoundary));
    // `ROOM` is the third.
    let mut deepest = ROOM;
    for _ in 3..limits::DEPTH {
        deepest = world.make_boundary(deepest);
    }
    let deeper = Command::MakeBoundary {
        parent: deepest,
        new: new_boundary(Limits::NONE),
    };
    assert_eq!(world.command(deeper), Err(Refusal::TooDeep));
    assert_eq!(world.command(make(2, deepest, "hi")), Err(Refusal::TooDeep));
}

#[test]
fn agents_nest_what_they_make_only_as_deep() {
    let mut world = one_agent(Limits::NONE);
    // Agent 1 is the third, its boundary the fourth, and the helper in it the fifth.
    world.finishes(1, vec![own_boundary("a"), inside("a", helper(2))]);
    let deepest = u128::try_from(limits::DEPTH).unwrap() - 3;
    for id in 2..deepest {
        world.finishes(id, vec![helper(id + 1)]);
    }
    for deeper in [helper(100), own_boundary("a")] {
        let mut world = world.clone();
        world.finishes(deepest, vec![deeper]);
        assert_eq!(world.why_failed(deepest), &Reason::Broke(Breach::TooDeep));
    }
}

#[test]
fn an_agent_makes_things_only_inside_itself() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    world.finishes(
        1,
        vec![own_boundary("mine"), inside("mine", own_boundary("in"))],
    );
    let inner = world.boundary(world.made_last());
    assert_eq!(inner.parent, Some(world.id_of(0)));
    // Another agent can't name it.
    let mut other = world.clone();
    other.finishes(2, vec![inside("mine", helper(3))]);
    assert_eq!(other.why_failed(2), &Reason::Broke(Breach::NoBoundary));
    world = world.with_message(1, "again");
    world.finishes(1, vec![own_boundary("mine")]);
    assert_eq!(world.why_failed(1), &Reason::Broke(Breach::BoundaryExists));
}

#[test]
fn a_helper_has_the_client_customer_and_family_of_its_maker() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![helper(1 << 40 | 2)]);
    assert_eq!(world.why_failed(1), &Reason::Broke(Breach::OtherFamily));
}

#[test]
fn the_ids_of_a_boundary_s_agents_begin_with_its_client_and_customer() {
    let mut world = one_agent(Limits::NONE);
    let mut numbered = |parent, client, customer| {
        let mut new = new_boundary(Limits::NONE);
        new.prefix = Prefix { client, customer };
        let made = world.command(Command::MakeBoundary { parent, new });
        made.map(|()| world.made_last())
    };
    assert_eq!(numbered(HOME, 0, 7), Err(Refusal::WrongPrefix));
    let client = numbered(HOME, 5, 0).unwrap();
    assert_eq!(numbered(client, 6, 0), Err(Refusal::WrongPrefix));
    assert_eq!(numbered(client, 0, 0), Err(Refusal::WrongPrefix));
    let customer = numbered(client, 5, 7).unwrap();
    assert_eq!(numbered(customer, 5, 8), Err(Refusal::WrongPrefix));

    let id = |client: u128, customer: u128| client << 96 | customer << 64 | 1;
    for wrong in [id(0, 0), id(5, 0), id(5, 8), id(6, 7)] {
        let made = world.command(make(wrong, customer, "hello"));
        assert_eq!(made, Err(Refusal::WrongPrefix));
    }
    world.command(make(id(5, 7), customer, "hello")).unwrap();
    let mixed = world.command(make(id(5, 7) + 1, HOME, "hello"));
    assert_eq!(mixed, Err(Refusal::WrongPrefix));
}

#[test]
fn nothing_moves_in_a_boundary_that_is_paused() {
    let mut world = one_agent(Limits::NONE);
    let ask = |tag| call(tag, Sending::Repeat, world.time);
    let step = world.step(1, StepResult::Open(vec![ask("a")]));
    let once = world.step(
        1,
        StepResult::Open(vec![call("b", Sending::Once, world.time)]),
    );

    // Neither the step that ran meanwhile nor a next one counts.
    let mut stopped = world.clone();
    stopped.change_boundary(TOP, BoundaryChange::Pause).unwrap();
    let twice = stopped.change_boundary(TOP, BoundaryChange::Pause);
    assert_eq!(twice, Err(Refusal::WrongState));
    let refused = stopped.apply(Record::Step(step.clone()));
    assert_eq!(refused, Err(Refusal::Stopped));
    assert_eq!(stopped.run(stopped.agent(1)), None);
    stopped
        .change_boundary(TOP, BoundaryChange::Resume)
        .unwrap();
    assert!(stopped.look_again);
    assert!(stopped.run(stopped.agent(1)).is_some());

    // A call that is on its way comes back, and its next attempt waits.
    world.apply_unchecked(Record::Step(once));
    let first = attempt(&world, 1, 1, 1, 0);
    world.change_boundary(HOME, BoundaryChange::Pause).unwrap();
    let claimed = world.try_unchecked(claim(first));
    assert_eq!(claimed, Err(Refusal::Stopped));

    let mut world = one_agent(Limits::NONE);
    world.apply_unchecked(Record::Step(step));
    world.change_boundary(HOME, BoundaryChange::Pause).unwrap();
    let failed = failed(0);
    world.settle(first, failed).unwrap();
    world.passes(Millis(5_000));
    let state = world.call(first.call).unwrap().state;
    assert!(matches!(state, CallState::Paused { .. }), "{state:?}");
    world.change_boundary(HOME, BoundaryChange::Resume).unwrap();
    world.passes(limits::PAUSED);
    assert!(world.has_task(&Task::Send(again(first))));
}

#[test]
fn what_an_agent_made_goes_when_it_ends() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(
        1,
        vec![own_boundary("a"), inside("a", helper(2)), helper(3)],
    );
    let made = world.made_last();
    world.finishes(2, vec![own_boundary("deep")]);
    let deep = world.made_last();
    assert_eq!(world.by_id(1).inside, 3);
    let mut world = world.with_message(1, "enough");
    world.finishes(1, vec![Effect::End { id: AgentId(1) }]);
    world.passes(Millis(0));
    assert_eq!(world.living(), []);
    // The history of its agents is kept as long as its own.
    assert!(matches!(world.boundary(made).life, Life::Ending { .. }));
    world.passes(limits::HISTORY);
    world.passes(Millis(0));
    for id in [made, deep] {
        assert!(!world.state.contains_key(&Key::Boundary(id, Section::Head)));
    }
}

#[test]
fn an_agent_deletes_a_boundary_that_it_made() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![own_boundary("a"), inside("a", helper(2))]);
    let mut world = world.with_message(1, "enough");
    let delete = || Effect::DeleteBoundary { name: "a".into() };
    world.finishes(1, vec![delete(), own_boundary("a")]);
    world.passes(Millis(0));
    assert_eq!(world.living(), [world.agent(1)]);
    // The name is free, and the new one is another boundary.
    assert_eq!(world.by_id(1).inside, 1);
    let mut world = world.with_message(1, "and more");
    world.finishes(1, vec![delete(), delete()]);
    assert_eq!(world.why_failed(1), &Reason::Broke(Breach::NoBoundary));
}

#[test]
fn a_deleted_boundary_leaves_nothing_behind() {
    let mut world = one_agent(Limits::NONE);
    let before = without_requests(&world);
    let outer = world.make_boundary(HOME);
    let inner = world.make_boundary(outer);
    // More than go in one piece.
    for id in 10..260 {
        world.command(make(id, inner, "hello")).unwrap();
    }
    world.finishes(10, vec![set("a", "b"), helper(5)]);
    world
        .change_boundary(outer, BoundaryChange::Delete)
        .unwrap();
    // It is gone for whoever asks, and its agents run no more.
    let later = world.change_boundary(inner, BoundaryChange::Pause);
    assert_eq!(later, Err(Refusal::NoBoundary));
    assert_eq!(
        world.command(make(9, inner, "hi")),
        Err(Refusal::NoBoundary)
    );
    assert_eq!(world.run(world.agent(11)), None);
    // The task that drops a reply is there for an hour.
    for wait in [Millis(0), limits::REQUEST] {
        world.passes(wait);
        for _ in 0..10 {
            world.passes(Millis(0));
        }
    }
    assert_eq!(without_requests(&world), before);
}

/// Whoever wrote hears of it, even if the rows go in the same tick.
#[test]
fn a_full_inbox_is_answered_before_a_deleted_boundary_goes() {
    let mut world = one_agent(Limits::NONE);
    let room = world.make_boundary(HOME);
    world.command(make(2, room, "hello")).unwrap();
    let requests: Vec<_> = (0..350)
        .map(|nonce| request(&world, 5_000 + nonce))
        .collect();
    let agent = world.agent(2);
    for request in &requests {
        let to = agent.id;
        let text = request.id.nonce.to_string().into_bytes();
        let command = Command::Message { to, text };
        let request = *request;
        world.apply_unchecked(Record::Outside { request, command });
    }
    world.change(agent, AgentChange::End).unwrap();
    world.change_boundary(room, BoundaryChange::Delete).unwrap();
    for _ in 0..20 {
        world.passes(Millis(0));
    }
    assert!(
        !world
            .state
            .contains_key(&Key::Boundary(room, Section::Head))
    );
    for request in requests {
        let (_, reply) = reply(&world.state, request.caller, request.id)
            .unwrap()
            .unwrap();
        assert_eq!(reply, Reply::PutAside);
    }
}

/// Money that was spent stays spent, even if nobody can say any more what for.
#[test]
fn a_deleted_boundary_s_calls_are_paid_at_the_worst_if_nobody_knows() {
    let mut world = one_agent(Limits::NONE);
    world.command(make(2, ROOM, "hello")).unwrap();
    let ask = |tag| call(tag, Sending::Once, world.time);
    world.opens(2, vec![ask("lost"), ask("known")]);
    let [lost, known] = [0, 1].map(|place| attempt(&world, 2, 1, 1, place));
    for sent in [lost, known] {
        world.apply_unchecked(claim(sent));
    }
    world.settle(lost, Evidence::Lost).unwrap();
    world.change_boundary(ROOM, BoundaryChange::Delete).unwrap();
    world.passes(Millis(0));
    // A gateway still has the other.
    assert!(
        world
            .state
            .contains_key(&Key::Boundary(ROOM, Section::Head))
    );
    world.settle(known, answered(3)).unwrap();
    world.passes(limits::REQUEST);
    assert!(
        !world
            .state
            .contains_key(&Key::Boundary(ROOM, Section::Head))
    );
    // The lost one costs 5 at the worst.
    let day = world.boundary(HOME).spending[0];
    assert_eq!((day.spent, day.held), (Money(5 + 3), Money(0)));
}

fn claim(attempt: Attempt) -> Record {
    let gateway = GatewayId(1);
    Record::Claim { attempt, gateway }
}

/// Everything but the clock and what is remembered of requests.
fn without_requests(world: &World) -> State {
    let mut state = without_clock(&world.state);
    state.retain(|key, _| {
        let forgets = matches!(key, Key::Task(Task::Wake(_, Due::Forget(..))));
        !forgets && !matches!(key, Key::Request(..))
    });
    state
}
