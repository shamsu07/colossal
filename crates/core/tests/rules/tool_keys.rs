//! Keys for tools, which the core keeps as they were sealed.

use colossal_core::{
    BoundaryChange, BoundaryId, Command, Key, Limits, Lock, Millis, Place, Refusal, Right, Section,
    limits, sealed_key,
};

use crate::by_hand::one_agent;
use crate::scripts::{HOME, ROOM, TOP, limit};
use crate::world::World;

pub(crate) fn put_key(boundary: BoundaryId, name: &str, size: usize) -> Command {
    let change = BoundaryChange::PutToolKey {
        name: name.into(),
        sealed: vec![7; size],
    };
    let id = boundary;
    Command::Boundary { id, change }
}

pub(crate) fn remove_key(boundary: BoundaryId, name: &str) -> Command {
    let (id, change) = (boundary, BoundaryChange::RemoveToolKey(name.into()));
    Command::Boundary { id, change }
}

impl World {
    /// The size of a sealed key, if it is there.
    fn size_of(&self, boundary: BoundaryId, name: &str) -> Option<usize> {
        let sealed = sealed_key(&self.state, boundary, &name.into()).unwrap();
        sealed.map(|sealed| sealed.len())
    }
}

#[test]
fn a_key_stays_in_its_boundary_until_it_is_replaced_or_removed() {
    let mut world = one_agent(Limits::NONE);
    let before = world.boundary(HOME).budget.bytes;
    world.command(put_key(HOME, "key", 40)).unwrap();
    assert_eq!(world.size_of(HOME, "key"), Some(40));
    for (boundary, name) in [(TOP, "key"), (ROOM, "key"), (HOME, "other")] {
        assert_eq!(world.size_of(boundary, name), None);
        let gone = world.command(remove_key(boundary, name));
        assert_eq!(gone, Err(Refusal::NoToolKey));
    }
    assert!(world.boundary(HOME).budget.bytes >= before + 43);
    world.command(put_key(HOME, "key", 50)).unwrap();
    assert_eq!(world.size_of(HOME, "key"), Some(50));
    world.command(remove_key(HOME, "key")).unwrap();
    assert_eq!(world.size_of(HOME, "key"), None);
    assert_eq!(world.boundary(HOME).budget.bytes, before);
}

#[test]
fn a_boundary_takes_only_so_many_keys_and_none_that_is_too_long() {
    let mut world = one_agent(Limits::NONE);
    let most = usize::try_from(limits::TOOL_KEY).unwrap();
    for bad in [
        put_key(HOME, "", 40),
        put_key(HOME, &"n".repeat(257), 40),
        put_key(HOME, "key", 0),
        put_key(HOME, "key", most + 1),
    ] {
        assert_eq!(world.command(bad), Err(Refusal::BadToolKey));
    }
    for number in 0..limits::TOOL_KEYS {
        let put = put_key(HOME, &number.to_string(), most);
        world.command(put).unwrap();
    }
    let one_more = put_key(HOME, "one more", 40);
    assert_eq!(world.command(one_more), Err(Refusal::TooManyToolKeys));
    // Another key in the place of one, and one elsewhere.
    world.command(put_key(HOME, "0", 40)).unwrap();
    world.command(put_key(ROOM, "0", 40)).unwrap();
}

#[test]
fn a_key_needs_room() {
    let mut world = one_agent(Limits::NONE);
    let bytes = world.boundary(HOME).budget.bytes + 100;
    let tight = Limits {
        bytes,
        ..Limits::NONE
    };
    world.command(limit(HOME, tight)).unwrap();
    let full = Refusal::NoRoom(Place::Boundary(HOME));
    assert_eq!(world.command(put_key(HOME, "key", 100)), Err(full));
    world.command(put_key(HOME, "key", 10)).unwrap();
}

/// With a key of their own account they would see what the boundary's agents ask for.
#[test]
fn whoever_may_bring_no_tools_may_bring_no_key() {
    let mut world = one_agent(Limits::NONE);
    let someone = world.add_person_with(ROOM, &Right::ALL);
    let put = || put_key(ROOM, "key", 40);
    assert_eq!(world.ask(someone, put()), Err(Refusal::NoOwnTools));
    world.command(put()).unwrap();
    for id in [HOME, ROOM] {
        world
            .change_boundary(id, BoundaryChange::OwnTools(Lock::Open))
            .unwrap();
    }
    world.ask(someone, put()).unwrap();
}

#[test]
fn keys_go_with_their_boundary() {
    let mut world = one_agent(Limits::NONE);
    world.command(put_key(ROOM, "key", 40)).unwrap();
    world.change_boundary(ROOM, BoundaryChange::Delete).unwrap();
    for _ in 0..20 {
        world.passes(Millis(0));
    }
    let mut keys = world.state.keys();
    assert!(!keys.any(|key| matches!(key, Key::Boundary(_, Section::ToolKey(_)))));
}
