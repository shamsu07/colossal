//! Build the replacement alongside the live store. Only a durable journal entry
//! makes a prepared replacement authoritative.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use redb::{Database, Durability, Error, ReadOnlyDatabase, WriteTransaction};
use rustix::fs::{CWD, RenameFlags, renameat_with};

use super::{CACHE, SNAPSHOT, STATE, Store, checkpoint, sync_parent};
use crate::{AgentId, Error as RuntimeError, Result};

/// Bound dirty pages even for many tiny rows by charging the row header too.
const BATCH: usize = 4 << 20;
/// Group short rows into one table open, independently of the transaction size.
const BUFFER: usize = 64 << 10;
const DIRECT: usize = 1 << 10;
const HEADER: usize = 24;

fn scratch(path: &Path, journal: u128, group: u64) -> PathBuf {
    path.with_file_name(format!(".colossal-{journal:032x}-{group}.receiving"))
}

/// The transaction must close before the database, and both before unlinking.
pub(crate) struct Stage {
    pending: Option<WriteTransaction>,
    bytes: usize,
    text: String,
    offsets: Vec<(AgentId, usize, usize)>,
    store: Store,
    receiving: Receiving,
}

struct Receiving {
    path: PathBuf,
    published: bool,
}

impl Drop for Receiving {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Store {
    pub(crate) fn stage(&self) -> Result<Stage> {
        let path = scratch(&self.path, self.journal, self.group);
        File::create_new(&path)?;
        let receiving = Receiving {
            path,
            published: false,
        };
        let mut builder = Database::builder();
        builder.set_cache_size(CACHE);
        let database = builder.create(&receiving.path).map_err(Error::from)?;
        Ok(Stage {
            pending: None,
            bytes: 0,
            text: String::new(),
            offsets: Vec::new(),
            store: Self {
                database: Arc::new(database),
                path: receiving.path.clone(),
                journal: self.journal,
                group: self.group,
                applied: 0,
                table: OnceCell::new(),
                recent: BTreeMap::new(),
                bytes: 0,
            },
            receiving,
        })
    }

    /// Call only after the journal has durably recorded this snapshot's base.
    pub(crate) fn activate(&mut self, index: u64) -> Result<()> {
        let ready = scratch(&self.path, self.journal, self.group).with_extension("ready");
        validate(&ready, self.journal, self.group, index, index)?;
        promote(&ready, &self.path)?;
        *self = Self::open(&self.path, self.journal, self.group, index, index)?;
        Ok(())
    }
}

impl Stage {
    /// Amortize opening the table across small rows. Large values go straight
    /// to redb, without copying into the scratch buffer.
    fn flush(&mut self, last: Option<(AgentId, &str, &str)>) -> Result<WriteTransaction, Error> {
        let transaction = match self.pending.take() {
            Some(transaction) => transaction,
            None => self.store.database.begin_write()?,
        };
        let mut table = transaction.open_table(STATE)?;
        let mut start = 0;
        for (id, middle, end) in self.offsets.drain(..) {
            table.insert((id.0, &self.text[start..middle]), &self.text[middle..end])?;
            start = end;
        }
        self.text.clear();
        if let Some((id, key, value)) = last {
            table.insert((id.0, key), value)?;
        }
        drop(table);
        Ok(transaction)
    }

    pub(crate) fn insert(&mut self, id: AgentId, key: &str, value: &str) -> Result<()> {
        let len = HEADER + key.len() + value.len();
        self.bytes += len;
        if self.bytes < BATCH
            && len < DIRECT
            && self.offsets.len() * HEADER + self.text.len() + len <= BUFFER
        {
            self.text.push_str(key);
            let middle = self.text.len();
            self.text.push_str(value);
            self.offsets.push((id, middle, self.text.len()));
            return Ok(());
        }
        let mut transaction = self.flush(Some((id, key, value)))?;
        if self.bytes >= BATCH {
            transaction
                .set_durability(Durability::None)
                .map_err(Error::from)?;
            transaction.commit().map_err(Error::from)?;
            self.bytes = 0;
        } else {
            self.pending = Some(transaction);
        }
        Ok(())
    }

    /// Make all batches and the checkpoint durable before exposing the ready name.
    pub(crate) fn prepare(mut self, index: u64, snapshot: &[u8]) -> Result<()> {
        if index == 0 {
            return Err(RuntimeError::Corrupt("snapshot at index zero".into()));
        }
        let transaction = self.flush(None)?;
        let snapshots = transaction.open_table(SNAPSHOT);
        let mut snapshots = snapshots.map_err(Error::from)?;
        snapshots
            .insert(index, (crc32fast::hash(snapshot), snapshot))
            .map_err(Error::from)?;
        drop(snapshots);
        self.store.applied = index;
        self.store.commit(transaction)?;
        let database = Arc::into_inner(self.store.database).expect("a stage takes no checkpoints");
        database.close().map_err(Error::from)?;
        let path = &self.receiving.path;
        File::open(path)?.sync_all()?;
        let ready = path.with_extension("ready");
        renameat_with(CWD, path, CWD, &ready, RenameFlags::NOREPLACE).map_err(io::Error::from)?;
        self.receiving.published = true;
        sync_parent(&ready)?;
        Ok(())
    }
}

fn validate(path: &Path, journal: u128, group: u64, minimum: u64, maximum: u64) -> Result<u64> {
    if !path.symlink_metadata()?.is_file() {
        return Err(RuntimeError::Corrupt(
            "expected regular snapshot store".into(),
        ));
    }
    let database = ReadOnlyDatabase::open(path).map_err(Error::from)?;
    checkpoint(&database, journal, group, minimum.max(1), maximum)
}

fn promote(ready: &Path, path: &Path) -> Result<()> {
    fs::rename(ready, path)?;
    sync_parent(path)?;
    Ok(())
}

/// Offline backup must not choose between two checkpoints or repair the source.
pub(crate) fn require_settled(path: &Path, journal: u128, group: u64) -> Result<()> {
    let ready = scratch(path, journal, group).with_extension("ready");
    match ready.symlink_metadata() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
        Ok(_) => Err(RuntimeError::Corrupt(format!(
            "pending snapshot for group {group}, reopen the node before backup"
        ))),
    }
}

/// Run under the journal lock before opening the live store. A crash before
/// the journal sync leaves a ready index ahead of the base. A crash after it
/// leaves an exact match, until the rename makes the new store live.
pub(crate) fn recover(path: &Path, journal: u128, group: u64, minimum: u64) -> Result<()> {
    let receiving = scratch(path, journal, group);
    match fs::remove_file(&receiving) {
        Ok(()) => (),
        Err(err) if err.kind() == io::ErrorKind::NotFound => (),
        Err(err) => return Err(err.into()),
    }
    let ready = receiving.with_extension("ready");
    let index = match validate(&ready, journal, group, minimum, u64::MAX) {
        Err(RuntimeError::Io(err)) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    if index == minimum {
        promote(&ready, path)
    } else {
        fs::remove_file(&ready)?;
        sync_parent(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::State;

    fn original(path: &Path) -> Store {
        let mut store = Store::open(path, 5, 0, 0, 0).unwrap();
        let old = State::from([("old".into(), "value".into())]);
        store.write(4, vec![(AgentId(1), old)]).unwrap();
        store.checkpoint(4).unwrap().sync(0, 4, b"").unwrap();
        store
    }

    #[test]
    fn backup_refuses_a_pending_store_or_a_dangling_ready_link() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        let receiving = scratch(&path, 5, 0);
        let ready = receiving.with_extension("ready");
        let store = original(&path);
        let stage = store.stage().unwrap();
        require_settled(&path, 5, 0).unwrap();
        stage.prepare(8, b"8").unwrap();
        drop(store);
        assert!(matches!(
            require_settled(&path, 5, 0),
            Err(RuntimeError::Corrupt(_))
        ));
        recover(&path, 5, 0, 4).unwrap();
        require_settled(&path, 5, 0).unwrap();
        std::os::unix::fs::symlink(&receiving, &ready).unwrap();
        assert!(matches!(
            require_settled(&path, 5, 0),
            Err(RuntimeError::Corrupt(_))
        ));
        assert!(matches!(
            recover(&path, 5, 0, 4),
            Err(RuntimeError::Corrupt(_))
        ));
    }

    #[test]
    fn cancelling_a_transfer_only_removes_its_own_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        let store = original(&path);
        let receiving = scratch(&path, 5, 0);
        let mut first = store.stage().unwrap();
        first
            .insert(AgentId(2), "pending", &"v".repeat(DIRECT))
            .unwrap();
        assert!(store.stage().is_err());
        assert!(receiving.is_file());
        drop(first);
        assert!(!receiving.exists());

        store.stage().unwrap().prepare(8, b"8").unwrap();
        assert!(store.stage().unwrap().prepare(9, b"9").is_err());
        assert!(!receiving.exists());
        drop(store);
        recover(&path, 5, 0, 8).unwrap();
        let mut store = Store::open(&path, 5, 0, 8, 8).unwrap();
        let mut bytes = Vec::new();
        store.rows().unwrap().fill(&mut bytes, HEADER).unwrap();
        assert!(bytes.is_empty());
    }

    #[test]
    fn a_crash_before_journal_commit_keeps_the_original_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        let store = original(&path);
        store.stage().unwrap().prepare(8, b"8").unwrap();
        drop(store);
        let receiving = scratch(&path, 5, 0);
        fs::write(&receiving, b"incomplete").unwrap();
        recover(&path, 5, 0, 4).unwrap();
        assert!(!receiving.exists());
        assert!(!receiving.with_extension("ready").exists());
        let store = Store::open(&path, 5, 0, 4, 4).unwrap();
        assert_eq!(store.state(AgentId(1)).unwrap()["old"], "value");
    }

    #[test]
    fn a_crash_after_journal_commit_promotes_all_batches_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        let store = original(&path);
        let mut stage = store.stage().unwrap();
        for agent in 3..4003 {
            stage.insert(AgentId(agent), "a", "é").unwrap();
            stage.insert(AgentId(agent), "雪", "").unwrap();
        }
        let large = "v".repeat(BATCH);
        stage.insert(AgentId(4003), "a", &large).unwrap();
        stage.insert(AgentId(4003), "b", "tail").unwrap();
        stage.prepare(8, b"8").unwrap();
        drop(store);
        recover(&path, 5, 0, 8).unwrap();
        recover(&path, 5, 0, 8).unwrap();
        let mut store = Store::open(&path, 5, 0, 8, 8).unwrap();
        assert!(store.state(AgentId(1)).unwrap().is_empty());
        let small = State::from([("a".into(), "é".into()), ("雪".into(), String::new())]);
        let mut count = 0;
        store
            .each(|id, state| {
                if id != AgentId(4003) {
                    assert_eq!(state, small);
                    count += 1;
                }
                true
            })
            .unwrap();
        assert_eq!(count, 4000);
        let rows = store.state(AgentId(4003)).unwrap();
        assert_eq!(rows["a"], large);
        assert_eq!(rows["b"], "tail");
    }

    #[test]
    fn activation_requires_the_exact_checkpoint_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store");
        let mut store = original(&path);
        let outbound = store.rows().unwrap();
        let mut stage = store.stage().unwrap();
        stage.insert(AgentId(1), "new", "value").unwrap();
        stage.prepare(8, b"8").unwrap();
        assert!(store.activate(7).is_err());
        assert_eq!(store.state(AgentId(1)).unwrap()["old"], "value");
        store.activate(8).unwrap();
        // The server cancels the old leader's scan before reading another row.
        drop(outbound);
        let expected = State::from([("new".into(), "value".into())]);
        assert_eq!(store.state(AgentId(1)).unwrap(), expected);
        assert_eq!(store.snapshot(8).unwrap(), b"8");
        store.checkpoint(9).unwrap().sync(8, 9, b"").unwrap();
        drop(store);
        let store = Store::open(&path, 5, 0, 9, 9).unwrap();
        assert_eq!(store.state(AgentId(1)).unwrap(), expected);
    }

    #[test]
    fn recovery_preserves_both_files_on_mismatched_or_stale_checkpoints() {
        for (journal, group, index) in [(6, 0, 9), (5, 1, 8), (5, 0, 7), (5, 0, 0)] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("store");
            drop(original(&path));
            let ready = scratch(&path, 5, 0).with_extension("ready");
            let mut wrong = Store::open(&ready, journal, group, 0, 0).unwrap();
            wrong
                .checkpoint(index)
                .unwrap()
                .sync(0, index, b"")
                .unwrap();
            drop(wrong);
            assert!(matches!(
                recover(&path, 5, 0, 8),
                Err(RuntimeError::Corrupt(_))
            ));
            assert!(ready.is_file());
            let store = Store::open(&path, 5, 0, 4, 4).unwrap();
            assert_eq!(store.state(AgentId(1)).unwrap()["old"], "value");
        }
    }
}
