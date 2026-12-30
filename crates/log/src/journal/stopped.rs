//! The journal of a node that doesn't run, to copy it or to look at what it holds. Nothing here
//! changes it, so it can be the only one that is left.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::Path;

use super::groups::parse;
use super::sync::{sync_all, sync_dir};
use super::{Locked, Saved};
use crate::Result;

/// No node can open the journal as long as this is there.
#[derive(Debug)]
pub struct Stopped {
    _lock: Locked,
    bytes: Vec<u8>,
}

impl Stopped {
    pub fn open(path: &Path) -> Result<Self> {
        let lock = Locked::at(File::open(path)?, path)?;
        Ok(Self {
            _lock: lock,
            bytes: fs::read(path)?,
        })
    }

    /// The journal's id, and what it holds of each group. That is what the node would find at its next
    /// start, without the write that a power cut left unfinished. Any other damage is an error.
    pub fn read(&self) -> Result<(u128, BTreeMap<u64, Saved>)> {
        let parsed = parse(&self.bytes)?;
        let groups = parsed.groups.into_iter();
        let saved = groups.map(|(id, (saved, _))| (id, saved));
        Ok((parsed.id, saved.collect()))
    }

    /// Writes the same journal to a new file, without the room that is left in this one. Returns when
    /// it is durable.
    pub fn copy(&self, to: &Path) -> Result<()> {
        let len = usize::try_from(parse(&self.bytes)?.len).expect("a place in the file");
        let mut file = File::create_new(to)?;
        file.write_all(&self.bytes[..len])?;
        sync_all(&file)?;
        sync_dir(to)
    }
}

#[cfg(test)]
mod tests {
    use super::super::Journal;
    use super::super::tests::{entries, open};
    use super::*;

    /// The bytes of a journal with so many entries, each a write of its own, and where they end.
    fn journal(path: &Path, count: u64) -> (Vec<u8>, usize) {
        let mut journal = open(path);
        for index in 1..=count {
            journal.write(0, vec![entries(index..=index, 1)]).unwrap();
            journal.sync().unwrap();
        }
        assert!(Stopped::open(path).is_err(), "a node has it");
        drop(journal);
        let bytes = fs::read(path).unwrap();
        let end = bytes.iter().rposition(|byte| *byte != 0).unwrap() + 1;
        (bytes, end)
    }

    #[test]
    fn a_copy_holds_what_the_next_start_would_find() {
        let directory = tempfile::tempdir().unwrap();
        let [path, copy] = ["journal", "copy"].map(|name| directory.path().join(name));
        let (whole, end) = journal(&path, 40);
        // A power cut leaves zeros in the sectors that didn't get to the disk.
        let last_sector = (end - 1) / 512 * 512;
        for (kept, count) in [(end, 40), (last_sector, 39)] {
            let mut bytes = whole.clone();
            bytes[kept..].fill(0);
            fs::write(&path, &bytes).unwrap();
            let _ = fs::remove_file(&copy);
            Stopped::open(&path).unwrap().copy(&copy).unwrap();
            assert_eq!(fs::read(&path).unwrap(), bytes, "it was only to be read");
            assert!(fs::metadata(&copy).unwrap().len() <= u64::try_from(kept).unwrap());

            let (id, found) = Stopped::open(&copy).unwrap().read().unwrap();
            assert_eq!(found[&0].entries.len(), count);
            for path in [&path, &copy] {
                let (journal, right) = Journal::open(path).unwrap();
                assert_eq!(id, journal.id());
                assert_eq!(found[&0].entries, right[&0].entries);
            }
        }
    }

    #[test]
    fn damage_is_neither_read_nor_copied() {
        let directory = tempfile::tempdir().unwrap();
        let [path, copy] = ["journal", "copy"].map(|name| directory.path().join(name));
        let (mut whole, end) = journal(&path, 5);
        whole.truncate(end + 512);
        for place in (0..end).filter(|place| whole[*place] != 0) {
            let mut bytes = whole.clone();
            bytes[place] ^= 1;
            fs::write(&path, &bytes).unwrap();
            let journal = Stopped::open(&path).unwrap();
            assert!(journal.read().is_err(), "{place}");
            assert!(journal.copy(&copy).is_err(), "{place}");
        }
        assert!(!copy.exists());
    }
}
