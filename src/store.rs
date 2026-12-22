//! Agents' state on disk: what their finished invocations wrote, as far as the log has committed,
//! and the snapshots of everything else that the log starts from. The log supplies checkpoint
//! bounds. Transfers scan a pinned view and build the replacement on disk in bounded batches (L6-D4).
//!
//! A write is durable once a later [`Unsynced::sync`] returns. Each commit binds the values to a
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
use std::sync::Arc;

use redb::{
    Database, Durability, Error, ReadOnlyDatabase, ReadableDatabase, ReadableTable, TableDefinition,
};

use crate::agent::{AgentId, State};
use crate::{Error as RuntimeError, Result};

/// Each agent's keys, in order of agent and then key.
const STATE: TableDefinition<(u64, &str), &str> = TableDefinition::new("state");

/// One row, in the same transaction as the last write.
const POSITION: TableDefinition<(), (u128, u64, u64)> = TableDefinition::new("position");

/// The state the log starts from, less what agents wrote, by the last entry it covers. Kept here,
/// since writing megabytes to the journal would hold up every group's commits.
/// Each snapshot after its checksum, since redb checks what it reads only when it repairs a file.
const SNAPSHOT: TableDefinition<u64, (u32, &[u8])> = TableDefinition::new("snapshot");

/// Cache per store. A node with 16 partitions allows 256 MiB plus one receiving store.
const CACHE: usize = 16 << 20;

/// What a store keeps in memory before it writes to the database. A commit's writes are small,
/// and a transaction for each would cost more than the steps that made them.
const BUFFER: usize = 1 << 20;

pub(crate) struct Store {
    database: Arc<Database>,
    path: PathBuf,
    journal: u128,
    group: u64,
    applied: u64,
    /// The latest values, which the database doesn't hold yet.
    recent: BTreeMap<AgentId, State>,
    /// At least what `recent` takes: overwritten values count until the next flush.
    bytes: usize,
}

/// What a store held when its checkpoint was taken, and maybe later writes. The store can be used
/// while this is made durable.
pub(crate) struct Unsynced(Arc<Database>);

impl Unsynced {
    /// Makes the store durable, with `snapshot` through entry `index`. The durable log starts from
    /// the one through `start` or, once more of it is durable, from a later one, so those stay.
    pub(crate) fn sync(&self, start: u64, index: u64, snapshot: &[u8]) -> Result<(), Error> {
        let transaction = self.0.begin_write()?;
        let mut snapshots = transaction.open_table(SNAPSHOT)?;
        snapshots.retain(|kept, _| kept >= start)?;
        snapshots.insert(index, (crc32fast::hash(snapshot), snapshot))?;
        drop(snapshots);
        // A durable commit covers the ones before it.
        Ok(transaction.commit()?)
    }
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
            database: Arc::new(database),
            path: path.to_owned(),
            journal,
            group,
            applied,
            recent: BTreeMap::new(),
            bytes: 0,
        })
    }

    /// The snapshot through entry `index`, which the log starts from.
    pub(crate) fn snapshot(&self, index: u64) -> Result<Vec<u8>> {
        read_snapshot(&*self.database, self.group, index)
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
        self.flush()?;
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
        // redb has one writer, so a flush during a sync would wait for the disk.
        if self.bytes < BUFFER || self.is_syncing() {
            return Ok(());
        }
        self.flush()
    }

    /// Whether an [`Unsynced`] is out.
    pub(crate) fn is_syncing(&self) -> bool {
        Arc::strong_count(&self.database) > 1
    }

    /// Takes every write so far, through entry `index`, to be made durable.
    pub(crate) fn checkpoint(&mut self, index: u64) -> Result<Unsynced, Error> {
        self.applied = self.applied.max(index);
        self.flush()?;
        Ok(Unsynced(self.database.clone()))
    }

    /// Moves the recent values to the database, where the next durable commit covers them.
    fn flush(&mut self) -> Result<(), Error> {
        let mut transaction = self.database.begin_write()?;
        transaction.set_durability(Durability::None)?;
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

fn position(database: &dyn ReadableDatabase) -> Result<Option<(u128, u64, u64)>, Error> {
    let transaction = database.begin_read()?;
    transaction.open_table(STATE)?;
    let table = transaction.open_table(POSITION)?;
    let position = table.get(())?;
    Ok(position.map(|value| value.value()))
}

fn checkpoint(
    database: &dyn ReadableDatabase,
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

fn read_snapshot(database: &dyn ReadableDatabase, group: u64, index: u64) -> Result<Vec<u8>> {
    let table = database.begin_read().map_err(Error::from)?;
    let table = table.open_table(SNAPSHOT).map_err(Error::from)?;
    let corrupt =
        |what| RuntimeError::Corrupt(format!("store for group {group}: {what} snapshot {index}"));
    let snapshot = table.get(index).map_err(Error::from)?;
    let snapshot = snapshot.ok_or_else(|| corrupt("no"))?;
    let (crc, bytes) = snapshot.value();
    if crc32fast::hash(bytes) != crc {
        return Err(corrupt("damaged"));
    }
    Ok(bytes.to_vec())
}

/// Check every checkpoint, including those a fresh node could rebuild. After a
/// process kill redb can require recovery even with a complete journal. Exercise
/// normal recovery on a disposable copy and preserve the staged bytes exactly.
/// Returns the snapshot through entry `snapshot`, for the caller to check.
pub(crate) fn verify_staged(
    path: &Path,
    journal: u128,
    group: u64,
    (minimum, maximum): (u64, u64),
    snapshot: Option<u64>,
) -> Result<Option<Vec<u8>>> {
    let read = |database: &dyn ReadableDatabase| {
        checkpoint(database, journal, group, minimum, maximum)?;
        snapshot
            .map(|index| read_snapshot(database, group, index))
            .transpose()
    };
    match ReadOnlyDatabase::open(path).map_err(Error::from) {
        Ok(database) => read(&database),
        Err(Error::RepairAborted) => {
            let scratch = path.with_extension("recovery");
            let mut copy = File::create_new(&scratch)?;
            std::io::copy(&mut File::open(path)?, &mut copy)?;
            drop(copy);
            let mut builder = Database::builder();
            builder.set_cache_size(CACHE);
            let database = builder.open(&scratch).map_err(Error::from)?;
            let snapshot = read(&database)?;
            drop(database);
            std::fs::remove_file(scratch)?;
            Ok(snapshot)
        }
        Err(err) => Err(err.into()),
    }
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
    fn a_store_takes_writes_while_its_checkpoint_syncs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        let mut store = Store::open(&path, 5, 0, 0, 0).unwrap();
        let write = |store: &mut Store, index, value: &str| {
            let writes = vec![(AgentId(1), state(&[("a", value)]))];
            store.write(index, writes).unwrap();
        };
        write(&mut store, 1, "1");
        let checkpoint = store.checkpoint(1).unwrap();
        let large = "2".repeat(BUFFER);
        write(&mut store, 2, &large);
        assert!(store.bytes >= BUFFER, "waits for the disk");
        assert_eq!(store.state(AgentId(1)).unwrap()["a"], large);
        checkpoint.sync(0, 1, b"").unwrap();
        let crashed = dir.path().join("crashed");
        std::fs::copy(&path, &crashed).unwrap();
        let crashed = Store::open(&crashed, 5, 0, 1, 1).unwrap();
        assert_eq!(crashed.state(AgentId(1)).unwrap()["a"], "1");

        drop(checkpoint);
        write(&mut store, 3, "3");
        assert_eq!(store.bytes, 0);
        assert_eq!(store.state(AgentId(1)).unwrap()["a"], "3");
    }

    #[test]
    fn writes_survive_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        let mut store = Store::open(&path, 5, 0, 0, 0).unwrap();
        store
            .write(4, vec![(AgentId(u64::MAX), state(&[("a", "1")]))])
            .unwrap();
        store.checkpoint(3).unwrap().sync(0, 3, b"").unwrap();
        drop(store);
        let store = Store::open(&path, 5, 0, 4, 4).unwrap();
        assert_eq!(
            store.state(AgentId(u64::MAX)).unwrap(),
            state(&[("a", "1")])
        );
    }

    #[test]
    fn a_store_keeps_every_snapshot_the_durable_log_may_start_from() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        let mut store = Store::open(&path, 5, 0, 0, 0).unwrap();
        let large = vec![7; 3 << 20];
        for (start, index, snapshot) in [(0, 2, &large[..]), (0, 4, b"4"), (2, 6, b"6")] {
            let checkpoint = store.checkpoint(index).unwrap();
            checkpoint.sync(start, index, snapshot).unwrap();
        }
        drop(store);
        let mut store = Store::open(&path, 5, 0, 6, 6).unwrap();
        assert_eq!(store.snapshot(2).unwrap(), large);
        assert_eq!(store.snapshot(4).unwrap(), b"4");
        assert_eq!(store.snapshot(6).unwrap(), b"6");
        store.checkpoint(8).unwrap().sync(6, 8, b"8").unwrap();
        assert!(matches!(store.snapshot(4), Err(RuntimeError::Corrupt(_))));
        assert_eq!(store.snapshot(6).unwrap(), b"6");
        drop(store);
        let staged = |index| verify_staged(&path, 5, 0, (8, 8), index);
        assert_eq!(staged(Some(8)).unwrap().unwrap(), b"8");
        assert!(matches!(staged(Some(4)), Err(RuntimeError::Corrupt(_))));
    }

    #[test]
    fn a_damaged_snapshot_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        let mut store = Store::open(&path, 5, 0, 0, 0).unwrap();
        let snapshot = [7; 100];
        let checkpoint = store.checkpoint(4).unwrap();
        checkpoint.sync(0, 4, &snapshot).unwrap();
        drop((checkpoint, store));
        let mut bytes = std::fs::read(&path).unwrap();
        let at = bytes.windows(100).position(|run| run == snapshot).unwrap();
        bytes[at] ^= 1;
        std::fs::write(&path, bytes).unwrap();

        let store = Store::open(&path, 5, 0, 4, 4).unwrap();
        assert!(matches!(store.snapshot(4), Err(RuntimeError::Corrupt(_))));
    }

    #[test]
    fn a_compacted_store_must_match_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        assert!(Store::open(&path, 5, 0, 1, 1).is_err());
        assert!(!path.exists());
        Store::open(&path, 5, 0, 0, 0)
            .unwrap()
            .checkpoint(4)
            .unwrap()
            .sync(0, 4, b"")
            .unwrap();
        for (id, group, lo, hi) in [(6, 0, 4, 4), (5, 1, 4, 4), (5, 0, 5, 6), (5, 0, 0, 3)] {
            assert!(matches!(
                Store::open(&path, id, group, lo, hi),
                Err(RuntimeError::Corrupt(_))
            ));
        }
        Store::open(&path, 5, 0, 4, 6).unwrap();
    }
}
