//! What a leader looks for once a boundary goes on.

use std::ops::Range;

use super::*;

impl Desk {
    /// Many agents who wait for a job, made without checking everything each time.
    fn crowd(&mut self, boundary: BoundaryId, agents: Range<u64>) {
        for id in agents {
            let record = self.asked(make(id, boundary, "a"));
            self.apply_unchecked(record);
        }
        self.check();
    }

    fn make_boundary(&mut self, parent: BoundaryId, name: &str) -> BoundaryId {
        let id = BoundaryId::made_by(RecordNumber(self.records + 1), 0);
        self.ask(Command::MakeBoundary {
            parent,
            name: name.into(),
            limits: Limits::NONE,
        });
        id
    }

    fn pause(&mut self, ids: &[BoundaryId]) {
        for &id in ids {
            let change = BoundaryChange::Pause;
            self.ask(Command::Boundary { id, change });
        }
    }

    fn resume(&mut self, ids: &[BoundaryId]) {
        for &id in ids {
            let change = BoundaryChange::Resume;
            self.ask(Command::Boundary { id, change });
        }
    }

    /// Looks until nothing is left to look for, and says how many parts that took.
    fn look(&mut self) -> usize {
        let mut parts = 0;
        while !self.work.looks.is_empty() {
            assert_eq!(self.work.next_wake(), Some(Time(0)));
            self.work.look_on(&self.rows).unwrap();
            self.check();
            parts += 1;
        }
        parts
    }

    fn ready(&self) -> usize {
        self.work.ready.count().0
    }
}

#[test]
fn a_boundary_that_goes_on_has_its_steps_and_calls_again() {
    let mut desk = Desk::new(booker).with_agent("a");
    desk.make(2, "b");
    desk.run_step();
    let [Action::Claim(attempt)] = desk.work.take_actions()[..] else {
        panic!("no call to claim");
    };
    let change = |change| Command::Boundary { id: HOME, change };
    desk.ask(change(BoundaryChange::Pause));
    assert!(desk.take_job().is_none());
    desk.ask(change(BoundaryChange::Resume));
    assert_eq!(desk.look(), 1);
    assert!(desk.take_job().is_some(), "of the second agent");
    assert!(matches!(desk.work.take_actions()[..], [Action::Claim(again)] if again == attempt));
}

/// Others may have thousands of calls that wait for a gateway or stand still, and anyone who has a
/// boundary may pause it and let it go on as often as they like.
#[test]
fn a_boundary_that_goes_on_leaves_the_calls_of_others_alone() {
    let mut desk = Desk::new(booker).with_agent("a");
    desk.run_step();
    assert!(matches!(desk.work.take_actions()[..], [Action::Claim(_)]));
    let small = BoundaryId::made_by(RecordNumber(desk.records + 1), 0);
    desk.ask(Command::MakeBoundary {
        parent: TOP,
        name: "small".into(),
        limits: Limits::NONE,
    });
    let change = |change| Command::Boundary { id: small, change };
    desk.ask(change(BoundaryChange::Pause));
    desk.ask(change(BoundaryChange::Resume));
    assert_eq!(desk.look(), 1);
    assert!(desk.work.take_actions().is_empty());
}

#[test]
fn many_agents_stop_and_go_on_a_part_at_a_time() {
    let mut desk = Desk::new(picky);
    desk.crowd(HOME, 0..450);
    desk.pause(&[HOME]);
    let mut left = Vec::new();
    while desk.ready() > 0 {
        assert_eq!(desk.take_job(), None);
        left.push(desk.ready());
        let is_behind = desk.work.next_wake() == Some(Time(0));
        assert_eq!(is_behind, desk.ready() > 0);
    }
    assert_eq!(left, [350, 250, 150, 50, 0]);

    desk.resume(&[HOME]);
    desk.work.look_on(&desk.rows).unwrap();
    assert_eq!(desk.ready(), 200);
    assert_eq!(desk.look(), 2);
    assert_eq!(desk.ready(), 450);
}

/// Otherwise the leader would go round and round until there is room.
#[test]
fn a_round_that_wants_no_jobs_calls_for_no_other() {
    let mut desk = Desk::new(picky);
    desk.crowd(HOME, 0..150);
    desk.pause(&[HOME]);
    assert_eq!(desk.take_job(), None);
    assert_eq!(desk.work.next_wake(), Some(Time(0)));
    desk.work.begin_round(&desk.rows).unwrap();
    assert_ne!(desk.work.next_wake(), Some(Time(0)));
    assert_eq!(desk.ready(), 50);
    assert_eq!(desk.take_job(), None);
    assert_eq!(desk.ready(), 0);
}

/// All of a customer's boundaries are looked for among the same tasks.
#[test]
fn boundaries_of_one_customer_share_a_look() {
    let mut desk = Desk::new(picky);
    let [a, b, other] = ["a", "b", "other"].map(|name| desk.make_boundary(ROOM, name));
    desk.crowd(ROOM, 0..300);
    desk.crowd(a, 300..305);
    desk.crowd(b, 305..310);
    desk.crowd(other, 310..315);
    desk.pause(&[a, b, other]);
    while desk.take_job().is_some() {}
    assert_eq!(desk.ready(), 0);

    desk.resume(&[a, b]);
    desk.work.look_on(&desk.rows).unwrap();
    // What goes on while the look is half through needs one more, however often that happens.
    for _ in 0..5 {
        desk.pause(&[a, b]);
        desk.resume(&[a, b]);
    }
    assert_eq!(desk.look(), 1 + 2);
    assert_eq!(desk.ready(), 10);
}
