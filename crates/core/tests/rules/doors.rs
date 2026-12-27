//! Who may write to whom: walls with two locks each, all shut at first.

use colossal_core::{
    BoundaryChange, BoundaryId, Breach, Command, Door, Effect, Event, Limits, Lock, Member, Millis,
    OwnDoor, Part, Place, Reason, Recipient, Refusal, Wall, Within, limits, wall_between,
};

use crate::by_hand::one_agent;
use crate::scripts::{HOME, ROOM, TOP, helper, id, make, name, unlock};
use crate::world::World;

fn lock(at: BoundaryId, door: Door) -> Command {
    let lock = Lock::Shut;
    Command::Boundary {
        id: at,
        change: BoundaryChange::Lock { door, lock },
    }
}

fn unlock_own(within: Within, door: OwnDoor) -> Effect {
    let lock = Lock::Open;
    Effect::Lock { within, door, lock }
}

fn send(to: u64, text: &str) -> Effect {
    Effect::Send {
        to: Recipient::Agent(id(to)),
        text: text.into(),
    }
}

impl World {
    fn wall(&self, from: u64, to: u64) -> Option<Wall> {
        wall_between(&self.state, self.agent(from), self.agent(to)).unwrap()
    }

    fn place(&self, id: u64) -> Place {
        Place::Agent(self.agent(id))
    }

    /// The events that agent `id` is given next.
    fn events(&self, id: u64) -> Vec<Event> {
        self.input(id).events
    }
}

fn shut_at(at: BoundaryId, door: Door) -> Wall {
    let at = Place::Boundary(at);
    Wall { at, door }
}

fn returned(to: u64) -> Event {
    Event::Returned {
        to: Recipient::Agent(id(to)),
    }
}

/// Agent 1 in `HOME`, whose agents may not write to each other.
fn shut() -> World {
    let mut world = one_agent(Limits::NONE);
    world.command(lock(HOME, Door::Among)).unwrap();
    world
}

#[test]
fn a_wall_looks_like_nobody_from_inside() {
    let mut world = shut().with_agent(2, "hello");
    world.finishes(2, vec![]);
    world.finishes(1, vec![send(2, "psst"), send(3, "psst")]);
    assert_eq!(world.events(1), [returned(2), returned(3)]);
    assert!(!world.by_id(2).is_ready());

    world.command(unlock(HOME, Door::Among)).unwrap();
    world.finishes(1, vec![send(2, "psst")]);
    assert_eq!(world.events(2).len(), 1);
}

#[test]
fn an_agent_and_those_it_made_always_hear_each_other() {
    let mut world = shut();
    let own = |name: &str, within| Effect::MakeBoundary {
        name: name.into(),
        within,
        limits: Limits::NONE,
    };
    let inner = Within::Boundary("inner".into());
    let Effect::Make { new, .. } = helper(3) else {
        unreachable!()
    };
    let deep = vec![
        own("outer", Within::Itself),
        own("inner", Within::Boundary("outer".into())),
        Effect::Make { within: inner, new },
        helper(2),
    ];
    world.finishes(1, deep);
    for (from, to) in [(1, 2), (2, 1), (1, 3), (3, 1), (3, 3)] {
        assert_eq!(world.wall(from, to), None);
    }
    // But not those of one maker each other, nor an agent the helpers of its helper.
    let at = world.place(1);
    let (from, to) = (world.place(2), world.wall(2, 3).unwrap().door);
    assert!(matches!(to, Door::Between { from: one, .. } if one == from));
    assert_eq!(world.wall(2, 3).unwrap().at, at);
    world.finishes(2, vec![helper(4)]);
    let door = Door::InFrom {
        from: at,
        to: world.place(4),
    };
    let at = world.place(2);
    assert_eq!(world.wall(1, 4), Some(Wall { at, door }));
    let door = Door::Out(world.place(4));
    assert_eq!(world.wall(4, 1), Some(Wall { at, door }));
}

/// Two agents of customers of different clients: each wall in between has to open for them.
#[test]
fn agents_of_two_clients_need_seven_yeses() {
    let mut world = shut();
    let mut client = |id: u64| {
        let client = world.make_boundary(TOP);
        let customer = world.make_boundary(client);
        let project = world.make_boundary(customer);
        world.command(make(id, project, "hello")).unwrap();
        [client, customer, project]
    };
    let [ours, theirs] = [client(11), client(12)];
    let (from, to) = (world.place(11), world.place(12));
    let [a, b] = [ours, theirs].map(|levels| levels.map(Place::Boundary));
    let inward = |to| Door::InFrom { from: a[0], to };
    let across = |from, to| Door::Between { from, to };
    let yeses = [
        (ours[2], Door::Out(from)),
        (ours[1], Door::Out(a[2])),
        (ours[0], Door::Out(a[1])),
        (TOP, across(a[0], b[0])),
        (theirs[0], inward(b[1])),
        (theirs[1], inward(b[2])),
        (theirs[2], inward(to)),
    ];
    for (at, door) in yeses {
        assert_eq!(world.wall(11, 12), Some(shut_at(at, door)));
        world.command(unlock(at, door)).unwrap();
    }
    assert_eq!(world.wall(11, 12), None);
    // The way back is another one.
    assert_eq!(world.wall(12, 11), Some(shut_at(theirs[2], Door::Out(to))));
    // Any lock alone stops it again.
    for (at, door) in yeses {
        world.command(lock(at, door)).unwrap();
        assert_eq!(world.wall(11, 12), Some(shut_at(at, door)));
        world.command(unlock(at, door)).unwrap();
    }
    // A door for all who get there does as well as one for this neighbour.
    world.command(lock(theirs[2], inward(to))).unwrap();
    world.command(unlock(theirs[2], Door::In(to))).unwrap();
    assert_eq!(world.wall(11, 12), None);
}

#[test]
fn a_door_between_two_opens_one_way() {
    let mut world = shut().with_agent(2, "hello");
    let across = |from, to| Door::Between { from, to };
    let (one, two) = (world.place(1), world.place(2));
    world.command(unlock(HOME, across(one, two))).unwrap();
    assert_eq!(world.wall(1, 2), None);
    let (at, door) = (Place::Boundary(HOME), across(two, one));
    assert_eq!(world.wall(2, 1), Some(Wall { at, door }));
}

#[test]
fn a_door_for_one_neighbour_is_shut_for_another() {
    let mut world = shut();
    world = world.with_agent(2, "hello");
    world.command(make(3, ROOM, "hello")).unwrap();
    let [one, two, inside] = [1, 2, 3].map(|id| world.place(id));
    let room = Place::Boundary(ROOM);
    for from in [one, two] {
        let door = Door::Between { from, to: room };
        world.command(unlock(HOME, door)).unwrap();
    }
    let door = Door::InFrom {
        from: one,
        to: inside,
    };
    world.command(unlock(ROOM, door)).unwrap();
    assert_eq!(world.wall(1, 3), None);
    let door = Door::InFrom {
        from: two,
        to: inside,
    };
    assert_eq!(world.wall(2, 3), Some(Wall { at: room, door }));
}

/// From its agent's wall on, a helper can go only where the agent could.
#[test]
fn a_helper_gets_out_only_through_its_agent() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    world.finishes(1, vec![helper(3), helper(4)]);
    let [agent, one, two] = [1, 3, 4].map(|id| world.place(id));
    let door = Door::Out(one);
    assert_eq!(world.wall(3, 2), Some(Wall { at: agent, door }));
    let member = |id| Member::Helper(name(id));
    let mut world = world.with_message(1, "open");
    let doors = vec![
        unlock_own(Within::Itself, OwnDoor::Out(member(3))),
        unlock_own(Within::Itself, OwnDoor::In(member(4))),
        unlock_own(Within::Itself, OwnDoor::Among),
    ];
    world.finishes(1, doors);
    for (from, to) in [(3, 2), (2, 4), (3, 4), (4, 3)] {
        assert_eq!(world.wall(from, to), None);
    }
    assert_eq!(
        world.wall(4, 2),
        Some(Wall {
            at: agent,
            door: Door::Out(two)
        })
    );
    // Around the agent it is as shut for the helper as for the agent.
    world.command(lock(HOME, Door::Among)).unwrap();
    let door = Door::Between {
        from: agent,
        to: world.place(2),
    };
    let at = Place::Boundary(HOME);
    assert_eq!(world.wall(3, 2), Some(Wall { at, door }));
    assert_eq!(world.wall(1, 2), Some(Wall { at, door }));
}

#[test]
fn an_agent_opens_doors_only_for_what_is_directly_inside() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    world.finishes(1, vec![helper(3)]);
    world.finishes(3, vec![helper(4)]);
    let mut world = world.with_message(1, "open");
    for id in [1, 2, 4, 99] {
        let mut world = world.clone();
        let door = OwnDoor::Out(Member::Helper(name(id)));
        world.finishes(1, vec![unlock_own(Within::Itself, door)]);
        let reason = &world.failure(1, 2).unwrap().reason;
        assert_eq!(*reason, Reason::Broke(Breach::NotInside), "{id}");
    }
    let elsewhere = unlock(HOME, Door::Out(world.place(3)));
    assert_eq!(world.command(elsewhere), Err(Refusal::NotInside));
}

#[test]
fn a_door_that_closes_keeps_what_arrived_and_returns_what_waits() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    world.finishes(2, vec![]);
    // Four fit into the share of a sender.
    let mails = (0..5).map(|number| send(2, &format!("{number}{}", "x".repeat(900_000))));
    world.finishes(1, mails.collect());
    world.command(lock(HOME, Door::Among)).unwrap();
    world.passes(limits::NO_ROOM);
    assert_eq!(world.by_id(2).inbox.messages, 4);
    assert_eq!(world.events(1), [returned(2)]);
    assert_eq!(world.count(|part| matches!(part, Part::Outgoing(..))), 0);
}

/// The names of what is gone never come back, so nothing would ever use or delete these doors.
#[test]
fn a_door_goes_with_what_it_is_for() {
    let mut world = one_agent(Limits::NONE).with_agent(2, "hello");
    world.finishes(1, vec![helper(3), helper(4)]);
    let mut world = world.with_message(1, "open");
    let member = |id| Member::Helper(name(id));
    let between = |from, to| OwnDoor::Between {
        from: member(from),
        to: member(to),
    };
    let doors = [
        between(3, 4),
        between(4, 3),
        OwnDoor::Out(member(3)),
        OwnDoor::In(member(3)),
    ];
    let doors = doors.map(|door| unlock_own(Within::Itself, door));
    world.finishes(1, doors.to_vec());
    let is_door = |part: &Part| matches!(part, Part::Door(..));
    assert_eq!(world.count(is_door), 6);
    let mut world = world.with_message(1, "enough");
    world.finishes(1, vec![Effect::EndHelper { name: name(3) }]);
    world.passes(Millis(0));
    world.passes(limits::HISTORY);
    assert_eq!(world.count(is_door), 0);
}

/// They stay for as long as the place they are in, and there may be a million between the helpers of
/// one agent.
#[test]
fn doors_count_as_bytes_like_everything_that_is_kept() {
    let mut world = one_agent(Limits::NONE);
    world.finishes(1, vec![helper(2), helper(3)]);
    let world = world.with_message(1, "go on");
    let member = |id| Member::Helper(name(id));
    let between = |from, to| OwnDoor::Between {
        from: member(from),
        to: member(to),
    };
    let doors = [between(2, 3), between(3, 2)];
    let bytes_after = |effects| {
        let mut world = world.clone();
        world.finishes(1, effects);
        world.by_id(1).budget.bytes
    };
    let effects = doors.map(|door| unlock_own(Within::Itself, door));
    assert!(bytes_after(effects.into()) > bytes_after(vec![]));
}

#[test]
fn a_boundary_without_room_opens_no_more_doors() {
    let mut world = shut();
    let first = Door::Out(world.place(1));
    world.command(unlock(HOME, first)).unwrap();
    let limits = Limits {
        bytes: world.boundary(HOME).budget.bytes,
        ..Limits::NONE
    };
    let change = BoundaryChange::Limit(limits);
    let limit = Command::Boundary { id: HOME, change };
    world.command(limit).unwrap();

    let full = Err(Refusal::NoRoom(Place::Boundary(HOME)));
    let second = Door::In(world.place(1));
    assert_eq!(world.command(unlock(HOME, second)), full);
    // These need no more than there is.
    world.command(unlock(HOME, first)).unwrap();
    world.command(unlock(HOME, Door::Among)).unwrap();
    world.command(lock(HOME, first)).unwrap();
}
