//! What the tests of this crate share with those of the crates around it: a provider and agents
//! that are made up, and the rules, to be checked from outside.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]
#![expect(
    clippy::missing_panics_doc,
    reason = "a check that fails is a test that fails"
)]

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::{AgentRef, Key, Next, Part, RecordNumber, Result, Row, Rows, Task, tasks};

mod history;
mod invariants;
mod people;
mod programs;
mod provider;
mod requests;
pub mod scripts;
mod stranger;
mod tools;
mod tree;
mod walls;

pub use history::{History, check_named_state};
pub use invariants::check;
pub use people::{check_right_of, is_allowed, people, who_may};
pub use provider::{Deed, Entry, Provider};
pub use stranger::{Dice, NAMES, about, any_setup, stranger};
pub use tree::{crowded, levels};
pub use walls::{check_arrivals, reached};

/// All rows, in memory.
pub type State = BTreeMap<Key, Row>;

pub fn hash(it: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    it.hash(&mut hasher);
    hasher.finish()
}

/// The next step of an agent that has something to do.
pub fn expect_step<T>(next: Result<Next<T>>) -> T {
    match next.unwrap() {
        Next::Step(step) => step,
        Next::Nothing => panic!("the agent has nothing to do"),
        Next::Outdated(turn, _) => panic!("the version of {turn:?} is gone"),
    }
}

/// Compares every row by its key, and what scans find of each agent and among the tasks.
pub fn assert_same(found: &dyn Rows, right: &State) {
    for (key, row) in right {
        assert_eq!(found.get(key).unwrap().as_ref(), Some(row), "{key:?}");
    }
    let right_tasks: Vec<Task> = right
        .keys()
        .filter_map(|key| match key {
            Key::Task(task) => Some(task.clone()),
            _ => None,
        })
        .collect();
    let found_tasks = tasks(found).map(Result::unwrap);
    assert_eq!(found_tasks.collect::<Vec<_>>(), right_tasks);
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
