//! What one record may read and move, so that no agent keeps all others waiting.

use colossal_core::testing::expect_step;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::ops::Range;
use std::sync::Arc;

use colossal_core::{
    AgentChange, Breach, Effect, Entry, Evidence, Key, Limits, Millis, Money, Part, Reason, Record,
    RecordNumber, Row, Rows, Seed, Sending, Stage, StepResult, apply, limits, next_input,
};

use crate::by_hand::{attempt, one_agent, set, timer};
use crate::scripts::{call, done, message, name, request};
use crate::world::World;

const MB: usize = 1 << 20;

/// Notes which rows are read.
pub(crate) struct Watched {
    rows: BTreeMap<Key, Row>,
    read: RefCell<Vec<Key>>,
}

impl Watched {
    pub(crate) fn new(world: &World) -> Self {
        let rows = world.state.iter();
        Self {
            rows: rows.map(|(key, row)| (key.clone(), row.clone())).collect(),
            read: RefCell::default(),
        }
    }

    pub(crate) fn steps_read(&self) -> usize {
        let is_step = |key: &&Key| matches!(key, Key::Agent(_, Part::Step(..)));
        self.read.borrow().iter().filter(is_step).count()
    }
}

impl Rows for Watched {
    fn get(&self, key: &Key) -> io::Result<Option<Row>> {
        self.read.borrow_mut().push(key.clone());
        Rows::get(&self.rows, key)
    }

    fn scan(&self, keys: Range<&Key>) -> Box<dyn Iterator<Item = io::Result<(Key, Row)>> + '_> {
        let rows = self.rows.scan(keys);
        Box::new(rows.inspect(|row| {
            if let Ok((key, _)) = row {
                self.read.borrow_mut().push(key.clone());
            }
        }))
    }

    fn put(&mut self, key: Key, row: Row) -> io::Result<()> {
        self.rows.put(key, row)
    }

    fn delete(&mut self, key: &Key) -> io::Result<()> {
        self.rows.delete(key)
    }
}

/// An agent whose open turn took so many steps, and which has something to do.
fn long_turn(steps: usize) -> World {
    let mut world = one_agent(Limits::NONE);
    for _ in 0..steps {
        let soon = timer(&world, "soon", 0);
        world.opens(1, vec![soon]);
        world.passes(Millis(0));
    }
    world
}

#[test]
fn a_long_turn_is_not_read_to_go_on_or_to_end() {
    let world = long_turn(10);
    let agent = world.agent(1);
    let watched = Watched::new(&world);
    let input = next_input(&watched, agent, world.time, Seed([0; 32]));
    assert_eq!(expect_step(input).events.len(), 1);
    assert_eq!(watched.steps_read(), 0);

    let mut watched = Watched::new(&world);
    let entry = Entry {
        number: RecordNumber(world.records + 1),
        time: world.time,
        record: Record::Step(world.step(1, done(vec![set("a", "b")]))),
    };
    apply(&mut watched, entry).unwrap();
    assert_eq!(watched.steps_read(), 0);
    let left = watched.rows.keys();
    assert_eq!(
        left.filter(|key| matches!(key, Key::Agent(_, Part::Step(..))))
            .count(),
        0
    );
}

#[test]
fn the_steps_of_a_turn_hold_only_so_much() {
    let mut world = one_agent(Limits::NONE);
    let asks = (0..6).map(|tag| {
        let mut ask = call(&tag.to_string(), Sending::Repeat, world.time);
        if let Effect::Call(new) = &mut ask {
            new.less.room = Some(limits::ANSWER);
        }
        ask
    });
    let step = world.step(1, StepResult::Open(asks.collect()));
    world.apply_unchecked(Record::Step(step));
    let answer = vec![b'a'; 8 * MB];
    for place in 0..6 {
        let evidence = Evidence::Answered {
            answer: answer.clone(),
            cost: Money(1),
        };
        let attempt = attempt(&world, 1, 1, 1, place);
        world.apply_unchecked(Record::Settle { attempt, evidence });
        assert_eq!(world.failure(1, 1), None);
        let left = world.input(1).given.left.steps;
        assert!(left < limits::STEPS_IN_TURN - u64::from(place) * limits::ANSWER);
        let soon = timer(&world, &format!("soon {place}"), 1);
        let step = world.step(1, StepResult::Open(vec![soon]));
        world.apply_unchecked(Record::Step(step));
    }
    let reason = &world.failure(1, 1).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::TurnTooLarge));
}

fn set_large(name: usize) -> Effect {
    set(&name.to_string(), &"x".repeat(MB))
}

#[test]
fn a_turn_writes_only_so_much() {
    let mut world = one_agent(Limits::NONE);
    let most = usize::try_from(limits::WRITES_IN_TURN).unwrap() / MB;
    for names in (0..=most).collect::<Vec<_>>().chunks(6) {
        let mut effects: Vec<_> = names.iter().map(|name| set_large(*name)).collect();
        effects.push(timer(&world, "soon", 0));
        let step = world.step(1, StepResult::Open(effects));
        world.apply_unchecked(Record::Step(step));
        world.apply_unchecked(Record::Tick);
    }
    let reason = &world.failure(1, 1).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::WritesTooMuch));
}

/// The old values have to be read, since the bytes that they free have to be known.
#[test]
fn a_turn_replaces_only_so_much() {
    let mut world = one_agent(Limits::NONE);
    let most = usize::try_from(limits::WRITES_IN_TURN).unwrap() / MB;
    let names: Vec<_> = (0..=most).collect();
    for (turn, names) in names.chunks(6).enumerate() {
        let step = world.step(1, done(names.iter().map(|name| set_large(*name)).collect()));
        world.apply_unchecked(Record::Step(step));
        world.apply_unchecked(message(
            request(&world, turn.try_into().unwrap()),
            b"more".to_vec(),
        ));
    }
    let delete = |name: &usize| Effect::Delete {
        name: name.to_string().as_str().into(),
    };
    let turn = world.input(1).turn.0;
    let mut enough = world.clone();
    let step = enough.step(1, done(names[2..].iter().map(delete).collect()));
    enough.apply_unchecked(Record::Step(step));
    assert_eq!(enough.failure(1, turn), None);
    let step = world.step(1, done(names.iter().map(delete).collect()));
    world.apply_unchecked(Record::Step(step));
    let reason = &world.failure(1, turn).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::ReplacesTooMuch));
}

#[test]
fn a_tick_stops_after_so_many_bytes() {
    let mut world = one_agent(Limits::NONE)
        .with_agent(2, "hello")
        .with_agent(3, "hello");
    for id in [1, 2, 3] {
        let effects = (0..7).map(set_large).collect();
        let step = world.step(id, done(effects));
        world.apply_unchecked(Record::Step(step));
        world.change(world.agent(id), AgentChange::End).unwrap();
    }
    world.time = world.time.after(limits::HISTORY);
    let values = |world: &World| world.count(|part| matches!(part, Part::Value(_)));
    let mut ticks = 0;
    while values(&world) > 0 {
        let before = values(&world);
        world.apply_unchecked(Record::Tick);
        assert!(before - values(&world) <= 8);
        ticks += 1;
    }
    assert_eq!(ticks, 3);
}

/// Each question alone is small, but hundreds of agents may have asked until the same moment.
#[test]
fn a_tick_leaves_to_the_next_one_what_is_too_much_at_once() {
    let mut world = one_agent(Limits::NONE)
        .with_agent(2, "hello")
        .with_agent(3, "hello");
    let deadline = world.time.after(Millis(60_000));
    let ask = |number: u64| Effect::Ask {
        tag: name(number),
        deadline,
        question: vec![b'q'; 900_000],
        room: 1,
    };
    for id in [1, 2, 3] {
        world.opens(id, (0..8).map(ask).collect());
    }
    world.time = deadline;
    let questions = |world: &World| world.count(|part| matches!(part, Part::Question(_)));
    for left in [14, 4, 0] {
        world.apply_unchecked(Record::Tick);
        assert_eq!(questions(&world), left);
    }
}

/// One agent's row can't tell how many it took in, but the turn counts them.
#[test]
fn a_turn_takes_in_only_so_many_requests() {
    let mut world = one_agent(Limits::NONE);
    let soon = timer(&world, "soon", 0);
    world.opens(1, vec![soon.clone()]);
    world.passes(Millis(0));
    let head = Key::Agent(world.agent(1), Part::Head);
    let Some(Row::Agent(agent)) = world.state.get_mut(&head) else {
        panic!("no agent");
    };
    let Stage::Open(turn) = &mut Arc::make_mut(agent).stage else {
        panic!("no open turn");
    };
    assert_eq!(turn.requests, 1);
    turn.requests = limits::REQUESTS_IN_TURN + 1;
    let step = world.step(1, StepResult::Open(vec![soon]));
    world.apply_unchecked(Record::Step(step));
    let reason = &world.failure(1, 1).unwrap().reason;
    assert_eq!(*reason, Reason::Broke(Breach::TooManyRequests));
}
