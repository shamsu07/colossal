//! A node's store on a simulated disk, which follows a log through whatever happens to a machine.

use std::collections::BTreeMap;

use colossal_core::testing::{Dice, stranger};
use colossal_core::{AgentRef, Entry, Key, Limits, Part, RecordNumber, Row, Rows, Task};
use colossal_store::faults::SimulatedDisk;
use colossal_store::{Checkpoint, Log, Memory, Received, Store, Sums, Whole};

use crate::scripts::world;

const MEMORY: Memory = Memory {
    changes: 1 << 20,
    cache: 1 << 20,
};

pub(crate) struct Node {
    pub(crate) disk: SimulatedDisk,
    pub(crate) store: Store,
    /// The last record that the log no longer has.
    pub(crate) trimmed: RecordNumber,
    writing: Option<Checkpoint>,
    pub(crate) dice: Dice,
}

impl Node {
    /// A node that has applied these records.
    pub(crate) fn of(entries: &[Entry]) -> Self {
        let disk = SimulatedDisk::default();
        let mut node = Self {
            store: open(&disk, RecordNumber(0), entries).unwrap(),
            disk,
            trimmed: RecordNumber(0),
            writing: None,
            dice: Dice(u64::try_from(entries.len()).unwrap()),
        };
        node.catch_up(entries);
        node
    }

    pub(crate) fn rows(&self) -> &dyn Rows {
        self.store.rows()
    }

    /// Applies what the log has after the state.
    pub(crate) fn catch_up(&mut self, entries: &[Entry]) {
        let applied = self.store.applied();
        for entry in entries.iter().filter(|entry| entry.number > applied) {
            self.store.apply(entry.clone()).unwrap();
        }
    }

    /// Starts again on what a power cut leaves of the disk.
    pub(crate) fn lose_power(&mut self, entries: &[Entry]) {
        self.disk = self.disk.after_power_cut(self.dice.roll(u64::MAX));
        self.writing = None;
        self.store = open(&self.disk, self.trimmed, entries).unwrap();
        self.catch_up(entries);
    }

    /// Moves to another machine by a copy.
    fn move_by_copy(&mut self, entries: &[Entry]) {
        let disk = SimulatedDisk::default();
        let mut store = open(&disk, RecordNumber(0), &[]).unwrap();
        let whole = copy(&self.store, &store).unwrap();
        self.trimmed = whole.record();
        store.replace(whole).unwrap();
        self.store = store;
        self.disk = disk;
        self.writing = None;
        self.catch_up(entries);
    }

    /// Does something of what a node does between two records, or nothing. Then `rows` have to be
    /// what the store holds.
    pub(crate) fn live_on(&mut self, entries: &[Entry], rows: &BTreeMap<Key, Row>) {
        // Each of these looks at the whole state, so a large one gets fewer.
        let sides = 40 + u64::try_from(rows.len()).unwrap();
        match self.dice.roll(sides) {
            0..6 => {
                if let Some(checkpoint) = self.store.checkpoint().unwrap() {
                    self.writing = Some(checkpoint);
                }
                return;
            }
            6..12 => {
                let Some(checkpoint) = self.writing.take() else {
                    return;
                };
                self.store.finish(&checkpoint.write().unwrap()).unwrap();
            }
            12 => {
                let Some(checkpoint) = self.writing.take() else {
                    return;
                };
                let before_cut = self.dice.roll(20);
                self.disk
                    .cut_power_after(self.disk.operations() + before_cut);
                let _ = checkpoint.write();
                self.lose_power(entries);
            }
            13 => self.lose_power(entries),
            14 => self.move_by_copy(entries),
            15..18 => {
                self.trimmed = self.store.saved();
                return;
            }
            _ => return,
        }
        assert_same(self.rows(), rows);
    }
}

pub(crate) fn open(
    disk: &SimulatedDisk,
    trimmed: RecordNumber,
    entries: &[Entry],
) -> colossal_store::Result<Store> {
    let log = Log {
        id: 7,
        trimmed,
        last: entries.last().map_or(trimmed, |entry| entry.number),
    };
    Store::open_simulated(disk, log, MEMORY)
}

/// Compares every row by its key, and what scans find of each agent and among the tasks.
pub(crate) fn assert_same(found: &dyn Rows, right: &BTreeMap<Key, Row>) {
    for (key, row) in right {
        assert_eq!(found.get(key).unwrap().as_ref(), Some(row), "{key:?}");
    }
    let tasks: Vec<Task> = right
        .keys()
        .filter_map(|key| match key {
            Key::Task(task) => Some(task.clone()),
            _ => None,
        })
        .collect();
    let found_tasks = colossal_core::tasks(found).map(Result::unwrap);
    assert_eq!(found_tasks.collect::<Vec<_>>(), tasks);
    let heads = right.keys().filter_map(|key| match key {
        Key::Agent(agent, Part::Head) => Some(*agent),
        _ => None,
    });
    for agent in heads {
        let next = AgentRef {
            birth: RecordNumber(agent.birth.0 + 1),
            ..agent
        };
        let (first, end) = (Key::Agent(agent, Part::Head), Key::Agent(next, Part::Head));
        let found: Vec<_> = found.scan(&first..&end).map(Result::unwrap).collect();
        let right: Vec<_> = right.scan(&first..&end).map(Result::unwrap).collect();
        assert_eq!(found, right);
    }
}

/// A log, and the rows that it leads to.
pub(crate) type History = (Vec<Entry>, BTreeMap<Key, Row>);

/// The log of a world with a bit of everything.
pub(crate) fn history(records: usize) -> History {
    let mut dice = Dice(1);
    let mut world = world(stranger, Limits::NONE);
    while world.state.entries().len() < records {
        crate::random::from_outside(&mut world, dice.roll(u64::MAX), &mut dice);
        for _ in 0..4 {
            let moves = world.moves();
            if !moves.is_empty() {
                let index = dice.roll(u64::try_from(moves.len()).unwrap());
                world.make(moves[usize::try_from(index).unwrap()].clone());
            }
        }
    }
    let mut entries = world.state.entries();
    entries.truncate(records);
    let rows = rows_of(&entries);
    (entries, rows)
}

pub(crate) fn rows_of(entries: &[Entry]) -> BTreeMap<Key, Row> {
    let mut rows = BTreeMap::new();
    for entry in entries {
        colossal_core::apply(&mut rows, entry.clone()).unwrap();
    }
    rows
}

pub(crate) fn apply(store: &mut Store, entries: &[Entry]) {
    for entry in entries {
        store.apply(entry.clone()).unwrap();
    }
}

pub(crate) fn checkpoint(store: &mut Store) -> colossal_store::Result<()> {
    let checkpoint = store.checkpoint()?.unwrap();
    store.finish(&checkpoint.write()?)
}

pub(crate) fn last(entries: &[Entry]) -> RecordNumber {
    entries.last().unwrap().number
}

/// The sums of a store that only ever applied these records.
pub(crate) fn sums_of(entries: &[Entry]) -> Sums {
    let mut calm = open(&SimulatedDisk::default(), RecordNumber(0), entries).unwrap();
    apply(&mut calm, entries);
    checkpoint(&mut calm).unwrap();
    *calm.sums()
}

pub(crate) fn copy(from: &Store, to: &Store) -> colossal_store::Result<Whole> {
    let mut incoming = to.receive()?;
    for piece in from.copy()? {
        match incoming.take(&piece?)? {
            Received::Part(rest) => incoming = *rest,
            Received::Whole(whole) => return Ok(whole),
        }
    }
    panic!("a copy ends with its whole");
}
