//! Agents' state on disk: what their finished invocations wrote, as far as the log has committed.
//! The log supplies checkpoint bounds. Transfers scan a pinned view and build the replacement
//! on disk in bounded batches (L6-D4).
//!
//! A write is durable once a later [`Store::sync`] returns. Each commit binds the values to a
//! journal, partition, and applied index. Each write sets keys to what the log says and none
//! removes one, so applying the log again from any entry the store already holds ends in the same
//! state: what the caller must not do is trim the log past the last sync, just as etcd trims its
//! log only behind what its backend has committed.
//!
//! The store is [redb](https://www.redb.org): a copy-on-write B-tree in one file, as etcd keeps
//! its state in bbolt. The design asks for an LSM tree that keeps values apart from keys, so that
//! long values are written about once (L2-D4). A B-tree also writes each value once per put, but
//! rewrites a whole page for a small one; gate G2.4 will tell whether that is too much.

mod rows;
mod stage;

pub(crate) use rows::Rows;
pub(crate) use stage::{Stage, recover, require_settled};

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};

use redb::{
    Database, Durability, Error, ReadOnlyDatabase, ReadableDatabase, ReadableTable, TableDefinition,
};

use crate::agent::{AgentId, State};
use crate::{Error as RuntimeError, Result};

/// Each agent's keys, in order of agent and then key.
const STATE: TableDefinition<(u64, &str), &str> = TableDefinition::new("state");

/// One row, in the same transaction as the last write.
const POSITION: TableDefinition<(), (u128, u64, u64)> = TableDefinition::new("position");

/// Cache per store. A node with 16 partitions allows 256 MiB plus one receiving store.
const CACHE: usize = 16 << 20;

/// What a store keeps in memory before it writes to the database. A commit's writes are small,
/// and a transaction for each would cost more than the steps that made them.
const BUFFER: usize = 1 << 20;

pub(crate) struct Store {
    database: Database,
    path: PathBuf,
    journal: u128,
    group: u64,
    applied: u64,
    /// The latest values, which the database doesn't hold yet.
    recent: BTreeMap<AgentId, State>,
    /// At least what `recent` takes: overwritten values count until the next flush.
    bytes: usize,
}

/// A pinned table for one wave of steps, under the store's recent values.
pub(crate) struct StateView<'a> {
    table: redb::ReadOnlyTable<(u64, &'static str), &'static str>,
    recent: &'a BTreeMap<AgentId, State>,
}

impl StateView<'_> {
    pub(crate) fn state(&self, id: AgentId) -> Result<State, Error> {
        let mut state = State::new();
        for pair in self.table.range((id.0, "")..)? {
            let (key, value) = pair?;
            let (agent, key) = key.value();
            if agent != id.0 {
                break;
            }
            state.insert(key.to_owned(), value.value().to_owned());
        }
        if let Some(recent) = self.recent.get(&id) {
            state.extend(recent.clone());
        }
        Ok(state)
    }
}

fn sync_parent(path: &Path) -> std::io::Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    File::open(dir.unwrap_or(Path::new(".")))?.sync_all()
}

impl Store {
    /// The store must cover everything missing from the log and cannot be newer than its tail.
    pub(crate) fn open(
        path: &Path,
        journal: u128,
        group: u64,
        minimum: u64,
        maximum: u64,
    ) -> Result<Self> {
        let mut builder = Database::builder();
        builder.set_cache_size(CACHE);
        let (database, applied) = if path.try_exists()? {
            let database = builder.open(path).map_err(Error::from)?;
            let index = checkpoint(&database, journal, group, minimum, maximum)?;
            (database, index)
        } else {
            if minimum > 0 {
                return Err(RuntimeError::Corrupt(format!(
                    "missing store for group {group} at compacted index {minimum}"
                )));
            }
            let database = builder.create(path).map_err(Error::from)?;
            initialize(&database, journal, group)?;
            sync_parent(path)?;
            (database, 0)
        };
        Ok(Self {
            database,
            path: path.to_owned(),
            journal,
            group,
            applied,
            recent: BTreeMap::new(),
            bytes: 0,
        })
    }

    /// What agent `id`'s finished invocations wrote.
    pub(crate) fn state(&self, id: AgentId) -> Result<State, Error> {
        self.view()?.state(id)
    }

    pub(crate) fn view(&self) -> Result<StateView<'_>, Error> {
        let transaction = self.database.begin_read()?;
        Ok(StateView {
            table: transaction.open_table(STATE)?,
            recent: &self.recent,
        })
    }

    /// Calls `visit` with each agent that has state, and its state, in order of agent.
    /// Return false and stop the scan as soon as the visitor refuses a row.
    pub(crate) fn each(
        &mut self,
        mut visit: impl FnMut(AgentId, State) -> bool,
    ) -> Result<bool, Error> {
        self.flush(Durability::None)?;
        let transaction = self.database.begin_read()?;
        let table = transaction.open_table(STATE)?;
        let mut current: Option<(AgentId, State)> = None;
        for pair in table.iter()? {
            let (key, value) = pair?;
            let (agent, key) = key.value();
            if let Some((id, state)) = current.take_if(|(id, _)| id.0 != agent)
                && !visit(id, state)
            {
                return Ok(false);
            }
            let (_, state) = current.get_or_insert_with(|| (AgentId(agent), State::new()));
            state.insert(key.to_owned(), value.value().to_owned());
        }
        Ok(current.is_none_or(|(id, state)| visit(id, state)))
    }

    /// Sets each agent's keys to the values it is paired with, which entries through `index` wrote.
    pub(crate) fn write(&mut self, index: u64, writes: Vec<(AgentId, State)>) -> Result<(), Error> {
        if writes.is_empty() {
            return Ok(());
        }
        // Recovery can reapply committed entries already present on disk.
        self.applied = self.applied.max(index);
        for (id, state) in writes {
            let bytes = state.iter().map(|(key, value)| key.len() + value.len());
            self.bytes += bytes.sum::<usize>();
            self.recent.entry(id).or_default().extend(state);
        }
        if self.bytes < BUFFER {
            return Ok(());
        }
        self.flush(Durability::None)
    }

    /// Makes every write so far durable.
    pub(crate) fn sync(&mut self, index: u64) -> Result<(), Error> {
        self.applied = self.applied.max(index);
        self.flush(Durability::Immediate)
    }

    /// Moves the recent values to the database.
    fn flush(&mut self, durability: Durability) -> Result<(), Error> {
        let mut transaction = self.database.begin_write()?;
        transaction.set_durability(durability)?;
        {
            let mut table = transaction.open_table(STATE)?;
            for (id, state) in &self.recent {
                for (key, value) in state {
                    table.insert((id.0, key.as_str()), value.as_str())?;
                }
            }
        }
        self.commit(transaction)?;
        self.recent.clear();
        self.bytes = 0;
        Ok(())
    }

    fn commit(&self, transaction: redb::WriteTransaction) -> Result<(), Error> {
        transaction
            .open_table(POSITION)?
            .insert((), (self.journal, self.group, self.applied))?;
        Ok(transaction.commit()?)
    }
}

fn initialize(database: &Database, journal: u128, group: u64) -> Result<(), Error> {
    let transaction = database.begin_write()?;
    transaction.open_table(STATE)?;
    transaction
        .open_table(POSITION)?
        .insert((), (journal, group, 0))?;
    transaction.commit()?;
    Ok(())
}

fn position(database: &impl ReadableDatabase) -> Result<Option<(u128, u64, u64)>, Error> {
    let transaction = database.begin_read()?;
    transaction.open_table(STATE)?;
    let table = transaction.open_table(POSITION)?;
    let position = table.get(())?;
    Ok(position.map(|value| value.value()))
}

fn checkpoint(
    database: &impl ReadableDatabase,
    journal: u128,
    group: u64,
    minimum: u64,
    maximum: u64,
) -> Result<u64> {
    let (source, partition, index) = position(database)?.ok_or_else(|| {
        RuntimeError::Corrupt(format!("missing store position for group {group}"))
    })?;
    if (source, partition) != (journal, group) || !(minimum..=maximum).contains(&index) {
        return Err(RuntimeError::Corrupt(format!(
            "store for group {group}: unexpected journal, group or index {index} (expected {minimum}..={maximum})"
        )));
    }
    Ok(index)
}

/// Check every checkpoint, including those a fresh node could rebuild. After a
/// process kill redb can require recovery even with a complete journal. Exercise
/// normal recovery on a disposable copy and preserve the staged bytes exactly.
pub(crate) fn verify_staged(
    path: &Path,
    journal: u128,
    group: u64,
    minimum: u64,
    maximum: u64,
) -> Result<()> {
    match ReadOnlyDatabase::open(path).map_err(Error::from) {
        Ok(database) => {
            checkpoint(&database, journal, group, minimum, maximum)?;
        }
        Err(Error::RepairAborted) => {
            let scratch = path.with_extension("recovery");
            let mut copy = File::create_new(&scratch)?;
            std::io::copy(&mut File::open(path)?, &mut copy)?;
            drop(copy);
            let mut builder = Database::builder();
            builder.set_cache_size(CACHE);
            let database = builder.open(&scratch).map_err(Error::from)?;
            checkpoint(&database, journal, group, minimum, maximum)?;
            drop(database);
            std::fs::remove_file(scratch)?;
        }
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

/// The old store lacked a checkpoint position. Compare every row against a fresh reconstruction.
pub(crate) fn same_state(previous: &Path, rebuilt: &Path) -> Result<bool, Error> {
    let old = ReadOnlyDatabase::open(previous)?
        .begin_read()?
        .open_table(STATE)?;
    let new = ReadOnlyDatabase::open(rebuilt)?
        .begin_read()?
        .open_table(STATE)?;
    let mut rows = new.iter()?;
    for pair in old.iter()? {
        let (key, value) = pair?;
        let Some((k, v)) = rows.next().transpose()? else {
            return Ok(false);
        };
        if (key.value(), value.value()) != (k.value(), v.value()) {
            return Ok(false);
        }
    }
    Ok(rows.next().transpose()?.is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(pairs: &[(&str, &str)]) -> State {
        let pairs = pairs.iter();
        pairs
            .map(|&(key, value)| (key.into(), value.into()))
            .collect()
    }

    #[test]
    #[ignore = "state read timing, run with --release --ignored --nocapture"]
    fn measure_wave_reads() {
        use std::hint::black_box;
        use std::time::Instant;

        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("store"), 1, 0, 0, 0).unwrap();
        let rows: Vec<_> = (0..1_000)
            .map(|id| (AgentId(id), state(&[("count", "235")])))
            .collect();
        store.write(1, rows).unwrap();
        store.sync(1).unwrap();
        let trial = |share: bool| {
            let start = Instant::now();
            for wave in 0..1_000 {
                let view = share.then(|| store.view().unwrap());
                for slot in 0..16 {
                    let id = AgentId((wave + 61 * slot) % 1_000);
                    let state = match &view {
                        Some(view) => view.state(id),
                        None => store.state(id),
                    }
                    .unwrap();
                    assert_eq!(state.len(), 1);
                    black_box(state);
                }
            }
            start.elapsed().as_nanos() / 16_000
        };
        // Warm both paths and alternate which one runs first.
        trial(false);
        trial(true);
        for i in 0..16 {
            let shared_first = i % 2 == 0;
            let first = trial(shared_first);
            let second = trial(!shared_first);
            let (single, shared) = if shared_first {
                (second, first)
            } else {
                (first, second)
            };
            println!("ns per lookup: single {single} shared {shared}");
        }
    }

    #[test]
    fn a_write_sets_keys_and_leaves_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("store"), 5, 0, 0, 0).unwrap();
        store
            .write(1, vec![(AgentId(1), state(&[("a", "1"), ("b", "1")]))])
            .unwrap();
        store
            .write(
                2,
                vec![
                    (AgentId(1), state(&[("b", "2")])),
                    (AgentId(2), state(&[("a", "3")])),
                ],
            )
            .unwrap();
        assert_eq!(
            store.state(AgentId(1)).unwrap(),
            state(&[("a", "1"), ("b", "2")])
        );
        assert_eq!(store.state(AgentId(3)).unwrap(), State::new());

        let mut each = Vec::new();
        assert!(
            store
                .each(|id, state| {
                    each.push((id, state));
                    true
                })
                .unwrap()
        );
        assert!(!store.each(|_, _| false).unwrap());
        assert_eq!(
            each,
            [
                (AgentId(1), state(&[("a", "1"), ("b", "2")])),
                (AgentId(2), state(&[("a", "3")])),
            ]
        );
    }

    #[test]
    fn writes_survive_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        let mut store = Store::open(&path, 5, 0, 0, 0).unwrap();
        store
            .write(4, vec![(AgentId(u64::MAX), state(&[("a", "1")]))])
            .unwrap();
        store.sync(3).unwrap();
        drop(store);
        let store = Store::open(&path, 5, 0, 4, 4).unwrap();
        assert_eq!(
            store.state(AgentId(u64::MAX)).unwrap(),
            state(&[("a", "1")])
        );
    }

    #[test]
    fn a_compacted_store_must_match_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        assert!(Store::open(&path, 5, 0, 1, 1).is_err());
        assert!(!path.exists());
        Store::open(&path, 5, 0, 0, 0).unwrap().sync(4).unwrap();
        for (id, group, lo, hi) in [(6, 0, 4, 4), (5, 1, 4, 4), (5, 0, 5, 6), (5, 0, 0, 3)] {
            assert!(matches!(
                Store::open(&path, id, group, lo, hi),
                Err(RuntimeError::Corrupt(_))
            ));
        }
        Store::open(&path, 5, 0, 4, 6).unwrap();
    }
}
