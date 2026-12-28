//! The state of a cluster that is gone, as it goes on in a new one.

use colossal_core::{
    Attempt, BoundaryChange, BoundaryId, CallState, Caller, Command, Digest, Evidence, GatewayId,
    Life, Limits, Millis, Money, Record, Refusal, Right, Sending, Task, find_person,
};

use crate::by_hand::{again, attempt, one_agent};
use crate::scripts::{HOME, TOP, call};
use crate::world::World;

impl World {
    fn restore(&mut self) -> Result<(), Refusal> {
        self.apply(Record::Restore {
            name: "first".into(),
            key: Digest::of(b"new"),
        })
    }

    fn change_life(&mut self, id: BoundaryId, change: BoundaryChange) -> Result<(), Refusal> {
        self.command(Command::Boundary { id, change })
    }

    fn claim(&mut self, attempt: Attempt) -> Result<(), Refusal> {
        let gateway = GatewayId(7);
        self.apply(Record::Claim { attempt, gateway })
    }

    fn is_unknown(&self, attempt: Attempt) -> bool {
        let call = self.call(attempt.call).unwrap();
        matches!(call.state, CallState::Unknown { .. })
    }
}

/// Agents 1 to 3 have a call out: a `once` call that waits for a gateway, one that a gateway has, and
/// one that may repeat.
fn calling() -> (World, [Attempt; 3]) {
    let mut world = one_agent(Limits::NONE);
    world = world.with_agent(2, "hello").with_agent(3, "hello");
    for (id, sending) in [(1, Sending::Once), (2, Sending::Once), (3, Sending::Repeat)] {
        let call = call("it", sending, world.time);
        world.opens(id, vec![call]);
    }
    let attempts = [1, 2, 3].map(|id| attempt(&world, id, 1, 1, 0));
    world.claim(attempts[1]).unwrap();
    (world, attempts)
}

#[test]
fn nobody_knows_what_became_of_the_once_calls_that_were_out() {
    let (mut world, [ready, claimed, repeating]) = calling();
    world.restore().unwrap();
    for attempt in [ready, claimed] {
        assert!(world.is_unknown(attempt));
        assert_eq!(world.claim(attempt), Err(Refusal::WrongState));
    }
    assert!(!world.is_unknown(repeating));

    world.change_life(TOP, BoundaryChange::Resume).unwrap();
    assert!(world.is_unknown(ready) && world.is_unknown(claimed));
    let cost = Money(0);
    world.settle(ready, Evidence::NotDone { cost }).unwrap();
    assert!(world.by_id(1).is_ready());
}

#[test]
fn nothing_goes_out_until_a_person_resumes() {
    let (mut world, [.., repeating]) = calling();
    // So nobody has to resume what stood still for a reason.
    world.change_life(HOME, BoundaryChange::Pause).unwrap();
    world.restore().unwrap();
    assert_eq!(world.boundary(TOP).life, Life::Paused);
    world.settle(repeating, Evidence::Lost).unwrap();
    world.passes(Millis(60_000));
    let next = Task::Send(again(repeating));
    assert!(!world.has_task(&next));

    world.change_life(TOP, BoundaryChange::Resume).unwrap();
    assert_eq!(world.boundary(HOME).life, Life::Paused);
    world.change_life(HOME, BoundaryChange::Resume).unwrap();
    world.passes(Millis(60_000));
    assert!(world.has_task(&next));
}

#[test]
fn a_state_that_stood_still_is_restored_as_it_was() {
    let (mut world, _) = calling();
    world.change_life(TOP, BoundaryChange::Pause).unwrap();
    world.restore().unwrap();
    assert_eq!(world.boundary(TOP).life, Life::Paused);
}

/// Even if someone had removed the first person, since the new cluster has no other key to hand out.
#[test]
fn the_first_person_has_a_new_key_and_all_others_keep_theirs() {
    for was_removed in [false, true] {
        let mut world = one_agent(Limits::NONE);
        let other = world.add_person_with(TOP, &Right::ALL);
        let before = find_person(&world.state, other).unwrap();
        if was_removed {
            let person = Caller::FIRST;
            world.ask(other, Command::RemovePerson { person }).unwrap();
        }
        world.restore().unwrap();
        let first = find_person(&world.state, Caller::FIRST).unwrap().unwrap();
        assert!(first.has_key(b"new"));
        assert_eq!(first.rights, Right::ALL.into());
        assert_eq!(find_person(&world.state, other).unwrap(), before);
    }
}

#[test]
fn there_is_nothing_to_restore_where_nothing_ever_began() {
    let mut world = World::new(crate::scripts::booker);
    assert_eq!(world.restore(), Err(Refusal::NoBoundary));
}
