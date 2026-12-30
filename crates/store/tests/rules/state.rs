//! Two states side by side: rows in memory, which are right by the core's own tests, and a store,
//! which has to give the same answers. Between records the store's node writes checkpoints, loses
//! its power, or is replaced by a copy.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::io;
use std::ops::{Deref, DerefMut, Range};
use std::rc::Rc;

use colossal_core::testing::hash;
use colossal_core::{Applied, Entry, Error, Key, Row, Rows};
use colossal_store::{OwnerCount, decode_record, encode_record, is_record};

use crate::node::Node;

#[derive(Default)]
pub(crate) struct State {
    rows: BTreeMap<Key, Row>,
    log: Log,
    follower: Follower,
}

#[derive(Default)]
enum Follower {
    /// None yet, as in a new state or a clone.
    #[default]
    None,
    Node(Box<Node>),
    /// None ever, since a test changed rows by hand and the log doesn't lead to them.
    Never,
}

/// Every record that was applied. Clones share it for as long as they have the same past.
#[derive(Clone, Default)]
struct Log {
    entries: Rc<RefCell<Vec<Entry>>>,
    length: usize,
}

impl Log {
    fn push(&mut self, entry: Entry) {
        if self.entries.borrow().len() > self.length {
            let past = self.entries.borrow()[..self.length].to_vec();
            self.entries = Rc::new(RefCell::new(past));
        }
        self.entries.borrow_mut().push(entry);
        self.length += 1;
    }

    fn entries(&self) -> Vec<Entry> {
        self.entries.borrow()[..self.length].to_vec()
    }
}

impl State {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Every record that it accepted.
    pub(crate) fn entries(&self) -> Vec<Entry> {
        self.log.entries()
    }
}

#[expect(clippy::needless_pass_by_value, reason = "it stands in for the core's")]
pub(crate) fn apply(state: &mut State, entry: Entry) -> Result<Applied, Error> {
    check_bytes(&state.rows, &entry);
    let right = colossal_core::apply(&mut state.rows, entry.clone());
    // The tests that go through all worlds clone one for each record. Some of those have to do.
    if matches!(state.follower, Follower::None)
        && (state.log.length == 0 || hash(&state.rows).is_multiple_of(50))
    {
        state.follower = Follower::Node(Box::new(Node::of(&state.log.entries())));
    }
    let was_accepted = right.is_ok();
    if was_accepted {
        state.log.push(entry.clone());
    }
    if let Follower::Node(node) = &mut state.follower
        && (was_accepted || node.dice.roll(8) == 0)
    {
        let found = node.store.apply(entry.clone());
        assert_eq!(format!("{found:?}"), format!("{right:?}"), "{entry:?}");
        let entries = &state.log.entries.borrow()[..state.log.length];
        if was_accepted {
            node.live_on(entries, &state.rows);
        } else {
            // The worlds use a refused record's number again, which a store doesn't allow.
            node.lose_power(entries);
        }
    }
    right
}

/// What the log holds of a record is read as the same by whoever has the rows before it.
fn check_bytes(rows: &BTreeMap<Key, Row>, entry: &Entry) {
    let mut bytes = Vec::new();
    encode_record(rows, (OwnerCount(1), entry.time), &entry.record, &mut bytes).unwrap();
    assert!(is_record(&bytes));
    let (stamp, record) = decode_record(rows, &mut &*bytes).unwrap();
    assert_eq!((stamp.time, &record), (entry.time, &entry.record));
}

impl Clone for State {
    fn clone(&self) -> Self {
        Self {
            rows: self.rows.clone(),
            log: self.log.clone(),
            follower: match self.follower {
                Follower::Never => Follower::Never,
                Follower::None | Follower::Node(_) => Follower::None,
            },
        }
    }
}

impl fmt::Debug for State {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.rows.fmt(formatter)
    }
}

impl PartialEq for State {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows
    }
}

impl Hash for State {
    fn hash<H: Hasher>(&self, hasher: &mut H) {
        self.rows.hash(hasher);
    }
}

impl Deref for State {
    type Target = BTreeMap<Key, Row>;

    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}

impl DerefMut for State {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.follower = Follower::Never;
        &mut self.rows
    }
}

impl<'a> IntoIterator for &'a State {
    type Item = (&'a Key, &'a Row);
    type IntoIter = std::collections::btree_map::Iter<'a, Key, Row>;

    fn into_iter(self) -> Self::IntoIter {
        self.rows.iter()
    }
}

/// Reads from both, which must agree.
impl Rows for State {
    fn get(&self, key: &Key) -> io::Result<Option<Row>> {
        let right = Rows::get(&self.rows, key)?;
        if let Follower::Node(node) = &self.follower {
            assert_eq!(node.rows().get(key)?, right, "{key:?}");
        }
        Ok(right)
    }

    fn scan(&self, keys: Range<&Key>) -> Box<dyn Iterator<Item = io::Result<(Key, Row)>> + '_> {
        let right: Vec<_> = self.rows.scan(keys.clone()).map(Result::unwrap).collect();
        if let Follower::Node(node) = &self.follower {
            let found: Vec<_> = node.rows().scan(keys).map(Result::unwrap).collect();
            assert_eq!(found, right);
        }
        Box::new(right.into_iter().map(Ok))
    }

    fn put(&mut self, _: Key, _: Row) -> io::Result<()> {
        unreachable!("`apply` writes to each of the two")
    }

    fn delete(&mut self, _: &Key) -> io::Result<()> {
        unreachable!("`apply` writes to each of the two")
    }
}
