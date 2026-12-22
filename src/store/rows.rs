//! Stream one consistent view of the state table while the replica keeps applying writes.

use redb::{Durability, Error, OwnedAccessGuard, ReadableDatabase};

use super::{STATE, Store};
use crate::Result;

type Key = (u64, &'static str);
type Row = (OwnedAccessGuard<Key>, OwnedAccessGuard<&'static str>);

/// The range owns its read transaction guard, pinning the pages visible at capture.
pub(crate) struct Rows {
    entries: redb::OwnedRange<Key, &'static str>,
    current: Option<Row>,
    offset: usize,
}

impl Store {
    pub(crate) fn rows(&mut self) -> Result<Rows> {
        self.flush(Durability::None)?;
        let transaction = self.database.begin_read().map_err(Error::from)?;
        let table = transaction.open_table(STATE).map_err(Error::from)?;
        let entries = table.range_owned(..).map_err(Error::from)?;
        Ok(Rows {
            entries,
            current: None,
            offset: 0,
        })
    }
}

impl Rows {
    /// Fill the rest of the block straight from redb pages. Retain the guards
    /// across a block boundary, avoiding a separate allocation or copy per row.
    pub(crate) fn fill(&mut self, out: &mut Vec<u8>, limit: usize) -> Result<()> {
        while out.len() < limit {
            if self.current.is_none() {
                self.current = self.entries.next().transpose().map_err(Error::from)?;
            }
            let Some((key, value)) = &self.current else {
                break;
            };
            let (agent, key) = key.value();
            let value = value.value();
            let mut skip = self.offset;
            for part in [
                &agent.to_le_bytes()[..],
                &(key.len() as u64).to_le_bytes(),
                &(value.len() as u64).to_le_bytes(),
                key.as_bytes(),
                value.as_bytes(),
            ] {
                if skip >= part.len() {
                    skip -= part.len();
                    continue;
                }
                let remaining = &part[skip..];
                let count = remaining.len().min(limit - out.len());
                out.extend_from_slice(&remaining[..count]);
                self.offset += count;
                if count < remaining.len() {
                    return Ok(());
                }
                skip = 0;
            }
            self.offset = 0;
            self.current = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Store;
    use crate::agent::{AgentId, State};

    fn row(agent: u64, key: &str, value: &str) -> (AgentId, State) {
        (AgentId(agent), State::from([(key.into(), value.into())]))
    }

    #[test]
    fn rows_pin_the_view_before_the_first_read_and_through_later_writes() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("store"), 5, 0, 0, 0).unwrap();
        store
            .write(1, vec![row(258, "é", "旧"), row(0, "", "")])
            .unwrap();
        let mut rows = store.rows().unwrap();
        store.write(2, vec![row(0, "", "new")]).unwrap();
        let mut first = Vec::new();
        rows.fill(&mut first, 24).unwrap();
        assert_eq!(first, [0; 24]);
        store
            .write(3, vec![row(258, "é", "new"), row(259, "a", "b")])
            .unwrap();
        let mut second = Vec::new();
        for limit in 1..=32 {
            rows.fill(&mut second, limit).unwrap();
        }
        assert_eq!(&second[..8], &258_u64.to_le_bytes());
        assert_eq!(&second[8..16], &2_u64.to_le_bytes());
        assert_eq!(&second[16..24], &3_u64.to_le_bytes());
        assert_eq!(&second[24..], "é旧".as_bytes());
    }
}
