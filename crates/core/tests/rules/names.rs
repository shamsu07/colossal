//! Names: whoever is asked for by name is the one with that name, or nobody.

use colossal_core::{
    AgentChange, AgentRef, Breach, Command, Digest, Effect, Event, HashKey, Key, Limits, Millis,
    Name, Origin, Part, Reason, Recipient, Refusal, Row, StepResult, find_agent, find_boundary,
    limits,
};

use crate::by_hand::one_agent;
use crate::scripts::{
    HOME, KEY, PROGRAM, ROOM, TOP, booker, helper, make, name, setup, to, world, world_with_key,
};
use crate::tree::{boundary, inside, own_boundary};
use crate::world::World;

fn find(world: &World, agent: u64) -> Option<AgentRef> {
    find_agent(&world.state, HOME, &name(agent)).unwrap()
}

/// The texts that an agent was sent and hasn't read.
fn inbox(world: &World, agent: AgentRef) -> usize {
    let messages = world.state.keys();
    let is_its = |key: &&Key| matches!(key, Key::Agent(of, Part::Inbox(_)) if *of == agent);
    messages.filter(is_its).count()
}

/// An app names agents after its users, and a user may choose any name.
#[test]
fn a_name_that_meets_another_s_never_reaches_its_agent() {
    let mut world = world_with_key(booker, Limits::NONE, HashKey::WEAK);
    // There are eight hashes, so some of nine names meet.
    let mut refused = Vec::new();
    for agent in 0..9 {
        match world.command(make(agent, HOME, "mine")) {
            Ok(()) => assert_eq!(world.head(find(&world, agent).unwrap()).name, name(agent)),
            Err(refusal) => {
                assert_eq!(refusal, Refusal::NameMeets);
                refused.push(agent);
            }
        }
    }
    assert!(!refused.is_empty());
    let living = world.living();
    for agent in refused {
        assert_eq!(find(&world, agent), None);
        let mail = |otherwise_make| Command::Message {
            boundary: HOME,
            name: name(agent),
            text: b"for me alone".to_vec(),
            otherwise_make,
        };
        for otherwise_make in [None, Some(setup(PROGRAM))] {
            let sent = world.command(mail(otherwise_make));
            assert_eq!(sent, Err(Refusal::NameMeets));
        }
    }
    assert_eq!(world.living(), living);
    assert!(living.iter().all(|agent| inbox(&world, *agent) == 1));
}

/// The same name in another boundary, or for another's helper, is another name.
#[test]
fn an_agent_with_the_same_name_from_elsewhere_is_never_the_one() {
    let mut world = world_with_key(booker, Limits::NONE, HashKey::WEAK);
    // They have the client and the customer of `ROOM`, so nothing but the hash tells their ids apart.
    let rooms: Vec<_> = (0..9).map(|_| world.make_boundary(ROOM)).collect();
    let made = rooms
        .iter()
        .map(|room| world.command(make(1, *room, "mine")));
    let made: Vec<_> = made.collect();
    assert!(made.contains(&Err(Refusal::NameMeets)));
    for (room, made) in rooms.iter().zip(made) {
        let found = find_agent(&world.state, *room, &name(1)).unwrap();
        assert_eq!(made.is_ok(), found.is_some());
        assert!(found.is_none_or(|agent| world.head(agent).boundary == *room));
    }

    for maker in 100..110 {
        let world = world_with_key(booker, Limits::NONE, HashKey::WEAK);
        let mut world = world.with_agent(maker, "hello");
        world.finishes(maker, (0..9).map(helper).collect());
        for agent in 0..9 {
            assert_eq!(find(&world, agent), None);
            let sent = world.command(to(HOME, agent, b"for me alone".to_vec()));
            assert!(matches!(sent, Err(Refusal::NoAgent | Refusal::NameMeets)));
        }
    }
}

/// Its code can't know which names meet, and must not fail because of it.
#[test]
fn a_helper_whose_id_is_taken_gets_the_next_free_one() {
    let mut world = world_with_key(booker, Limits::NONE, HashKey::WEAK).with_agent(1, "hello");
    let helpers: Vec<_> = (100..120).map(helper).collect();
    world.finishes(1, helpers);
    assert_eq!(world.living().len(), 21);
    for agent in 100..120 {
        assert_eq!(world.agent(agent).id.0 >> 40, world.agent(1).id.0 >> 40);
        assert_eq!(world.by_id(agent).maker, Some(world.agent(1)));
    }
}

/// Whoever knows a name and where it was given can't work out the id without the key.
#[test]
fn an_id_depends_on_the_key_and_on_who_gave_the_name() {
    let id = |key| {
        let world = world_with_key(booker, Limits::NONE, HashKey([key; 32]));
        world.with_agent(1, "hello").agent(1).id.0
    };
    let (one, other) = (id(1), id(2));
    assert!(one >> 96 != other >> 96 && one << 64 != other << 64);

    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![helper(2)]);
    let outer = world.agent(2);
    world.finishes(2, vec![helper(2)]);
    let inner = world.living().into_iter().find(|agent| {
        let head = world.head(*agent);
        head.maker == Some(outer)
    });
    assert!(inner.unwrap().id.0.abs_diff(outer.id.0) > 1);
}

#[test]
fn a_name_belongs_to_whoever_gave_it() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![helper(2)]);
    let its = world.agent(2);
    // People can have an agent 2 as well, here and in another boundary, and reach their own.
    assert_eq!(world.command(to(HOME, 2, vec![])), Err(Refusal::NoAgent));
    world.command(make(2, HOME, "ours")).unwrap();
    world.command(make(2, ROOM, "theirs")).unwrap();
    let ours = find(&world, 2).unwrap();
    let theirs = find_agent(&world.state, ROOM, &name(2)).unwrap().unwrap();
    assert!(its != ours && ours != theirs && its != theirs);
    world.command(to(ROOM, 2, vec![])).unwrap();
    assert_eq!([its, ours, theirs].map(|it| inbox(&world, it)), [1, 1, 2]);

    assert_eq!(
        world.command(make(2, HOME, "again")),
        Err(Refusal::AgentExists)
    );
    let mut world = world.with_message(1, "more");
    world.finishes(1, vec![helper(2)]);
    let reason = &world.failure(1, 2).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::HelperExists));
}

#[test]
fn a_name_is_free_again_when_its_owner_ends() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![helper(2)]);
    let mut world = world.with_message(1, "again");
    let end = Effect::EndHelper { name: name(2) };
    world.finishes(1, vec![end.clone(), end]);
    world.passes(Millis(0));
    let mut world = world.with_message(1, "once more");
    world.finishes(1, vec![helper(2)]);
    assert!(world.failure(1, 3).is_none());

    let before = world.agent(1);
    world.change(before, AgentChange::End).unwrap();
    assert_eq!(find(&world, 1), None);
    world.command(make(1, HOME, "a new one")).unwrap();
    let after = find(&world, 1).unwrap();
    assert_eq!((after.id, after != before), (before.id, true));
}

fn send(to: Recipient, text: &str) -> Effect {
    let text = text.into();
    Effect::Send { to, text }
}

/// Whoever wrote the messages that an agent is given next.
fn senders(world: &World, agent: u64) -> Vec<Origin> {
    let events = world.input(agent).events.into_iter();
    let messages = events.map(|event| match event {
        Event::Message(message) => message.from,
        other => panic!("{other:?}"),
    });
    messages.collect()
}

#[test]
fn a_maker_hears_which_of_its_helpers_wrote_or_failed() {
    let mut world = one_agent(Limits::NONE).with_agent(3, "hello");
    world.finishes(1, vec![helper(2)]);
    let [maker, by_its_maker, stranger] = [1, 2, 3].map(|id| world.agent(id));
    assert_eq!(senders(&world, 2), [Origin::Agent(maker)]);
    for (from, text) in [(2, "I am done"), (3, "hi")] {
        world.finishes(from, vec![send(Recipient::Agent(maker.id), text)]);
    }
    let write = send(Recipient::Agent(by_its_maker.id), "fail");
    let known = Origin::Helper(by_its_maker, name(2));
    assert_eq!(senders(&world, 1), [known.clone(), Origin::Agent(stranger)]);
    world.finishes(1, vec![write]);
    world.does(2, StepResult::Failed("no".to_owned()));
    assert_eq!(senders(&world, 1), [known]);
}

#[test]
fn a_maker_writes_to_a_helper_by_the_name_that_it_gave() {
    let mut world = one_agent(Limits::NONE);
    let to = || Recipient::Helper(name(2));
    world.finishes(1, vec![helper(2), send(to(), "first")]);
    assert_eq!(world.input(2).events.len(), 2);
    let mut world = world.with_message(1, "end it");
    let end = Effect::EndHelper { name: name(2) };
    world.finishes(1, vec![end]);
    world.passes(Millis(0));
    let mut world = world.with_message(1, "write to it");
    world.finishes(1, vec![send(to(), "are you there?")]);
    assert_eq!(world.input(1).events, [Event::Returned { to: to() }]);
}

/// Only its maker knows it by this name.
#[test]
fn nobody_else_writes_to_a_helper_by_its_name() {
    let mut world = one_agent(Limits::NONE).with_agent(3, "hello");
    world.finishes(1, vec![helper(2)]);
    // Nor does anyone reach those that people named.
    for (from, to) in [(3, 2), (3, 1), (1, 3)] {
        let to = Recipient::Helper(name(to));
        let mut world = world.clone().with_message(from, "write");
        world.finishes(from, vec![send(to.clone(), "hi")]);
        assert_eq!(world.input(from).events, [Event::Returned { to }]);
    }
}

#[test]
fn a_message_that_waited_for_a_helper_comes_back_with_its_name() {
    let mut world = one_agent(Limits::NONE);
    let to = Recipient::Helper(name(2));
    let large = |number: u8| send(to.clone(), &format!("{number}{}", "x".repeat(900_000)));
    world.finishes(1, vec![helper(2)]);
    let mut world = world.with_message(1, "write");
    world.finishes(1, (0..5).map(large).collect());
    assert_eq!(world.count(|part| matches!(part, Part::Outgoing(..))), 1);
    let mut world = world.with_message(1, "end it");
    world.finishes(1, vec![Effect::EndHelper { name: name(2) }]);
    world.passes(limits::NO_ROOM);
    world.passes(limits::NO_ROOM);
    assert_eq!(world.input(1).events, [Event::Returned { to: to.clone() }]);
}

/// A boundary that is being deleted may be deleted again with the one around it.
#[test]
fn a_name_that_has_a_new_owner_stays_with_it() {
    let mut world = one_agent(Limits::NONE);
    let delete = |name: &str| Effect::DeleteBoundary { name: name.into() };
    let effects = vec![
        own_boundary("outer"),
        inside("outer", own_boundary("a")),
        delete("a"),
        own_boundary("a"),
        delete("outer"),
    ];
    world.finishes(1, effects);
    world.passes(Millis(0));
    let mut world = world.with_message(1, "go on");
    world.finishes(1, vec![inside("a", helper(2))]);
    assert_eq!(world.failure(1, 2), None);
}

/// As one record, so that two first messages at once can't get in each other's way.
#[test]
fn a_message_makes_its_agent_if_there_is_none() {
    let mut world = world(booker, Limits::NONE);
    let first = |text: &str| Command::Message {
        boundary: HOME,
        name: name(7),
        text: text.into(),
        otherwise_make: Some(setup(PROGRAM)),
    };
    world.command(first("one")).unwrap();
    let agent = find(&world, 7).unwrap();
    world.command(first("two")).unwrap();
    assert_eq!(world.living(), [agent]);
    assert_eq!(inbox(&world, agent), 2);
}

#[test]
fn people_find_their_boundaries_by_name() {
    let mut world = world(booker, Limits::NONE);
    let find = |world: &World, parent, name: &str| {
        find_boundary(&world.state, parent, &name.into()).unwrap()
    };
    assert_eq!(find(&world, TOP, "home"), Some(HOME));
    assert_eq!(find(&world, HOME, "room"), Some(ROOM));
    assert_eq!(find(&world, TOP, "room"), None);
    let again = world.command(boundary(TOP, "home"));
    assert_eq!(again, Err(Refusal::BoundaryExists));
    world.command(boundary(TOP, "room")).unwrap();
    assert!(find(&world, TOP, "room").is_some_and(|it| it != ROOM));
}

#[test]
fn a_new_thing_has_a_name_of_1_to_256_bytes() {
    let mut world = world(booker, Limits::NONE);
    for (length, is_right) in [(0, false), (1, true), (limits::NAME, true), (257, false)] {
        let name = Name("n".repeat(length));
        let expected = if is_right {
            Ok(())
        } else {
            Err(Refusal::BadName)
        };
        assert_eq!(world.command(boundary(HOME, &name.0)), expected);
        let message = Command::Message {
            boundary: HOME,
            name,
            text: vec![],
            otherwise_make: Some(setup(PROGRAM)),
        };
        assert_eq!(world.command(message), expected);
    }
}

/// The first boundary on a way into the tree is a client's and the second a customer's. All agents
/// further in have their numbers, and so lie side by side.
#[test]
fn ids_begin_with_a_client_and_a_customer() {
    let mut world = world(booker, Limits::NONE);
    let inner = world.make_boundary(ROOM);
    let other = world.make_boundary(HOME);
    let prefix = [TOP, HOME, ROOM, inner, other].map(|id| world.boundary(id).prefix);
    let [outermost, client, customer, deeper, next] = prefix;
    assert_eq!((outermost.client, outermost.customer), (0, 0));
    assert!(client.client != 0 && client.customer == 0);
    assert!(customer.client == client.client && customer.customer != 0);
    assert_eq!(deeper, customer);
    assert!(next.client == client.client && next.customer != customer.customer);
    world.command(make(1, inner, "hello")).unwrap();
    // What an agent makes is no other client's or customer's.
    world.command(make(2, HOME, "hello")).unwrap();
    world.finishes(2, vec![own_boundary("mine")]);
    assert_eq!(world.boundary(world.made_last()).prefix, client);
    let first = u128::from(customer.client) << 32 | u128::from(customer.customer);
    assert_eq!(world.agent(1).id.0 >> 64, first);
}

/// It is drawn once, and nobody can set it to one whose hashes they know.
#[test]
fn the_key_of_the_hash_stays() {
    let mut world = one_agent(Limits::NONE);
    let begin = Command::Begin {
        hash_key: HashKey::WEAK,
        limits: Limits::NONE,
        name: "me".into(),
        key: Digest::of(b"mine"),
    };
    assert_eq!(world.command(begin), Err(Refusal::HasBegun));
    let key = world.state.get(&Key::HashKey);
    assert_eq!(key, Some(&Row::HashKey(KEY)));
}
