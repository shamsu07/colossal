//! A directory that is only read. What redb writes to open a file, such as repairs after a crash, stays
//! in memory. So a backup, or all that is left of a machine, can be read without changing it.

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use redb::{BackendError, Builder, Database, StorageBackend};

use crate::Result;
use crate::disk::{Directory, Disk, Name};

const BLOCK: u64 = 4096;

/// The files by the names that they have by now, whatever they are called on the disk.
#[derive(Debug)]
pub(crate) struct Unchanged(Mutex<Files>);

type Files = BTreeMap<Name, Layered>;

impl Unchanged {
    pub(crate) fn new(directory: &Directory) -> io::Result<Self> {
        let mut files = BTreeMap::new();
        for name in [Name::State, Name::Half, Name::Whole] {
            match File::open(directory.path(name)) {
                Ok(file) => {
                    files.insert(name, Layered::over(file)?);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Self(Mutex::new(files)))
    }

    fn files(&self) -> MutexGuard<'_, Files> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Disk for Unchanged {
    fn open(&self, name: Name, builder: &Builder) -> Result<Database> {
        let file = self.files().entry(name).or_default().clone();
        Ok(builder.create_with_backend(file)?)
    }

    fn has(&self, name: Name) -> io::Result<bool> {
        Ok(self.files().contains_key(&name))
    }

    fn taken(&self, name: Name) -> io::Result<u64> {
        let file = self.files().get(&name).cloned();
        let file = file.ok_or(io::ErrorKind::NotFound)?;
        Ok(file.contents().len)
    }

    fn rename(&self, from: Name, to: Name) -> io::Result<()> {
        let mut files = self.files();
        let file = files.remove(&from).ok_or(io::ErrorKind::NotFound)?;
        files.insert(to, file);
        Ok(())
    }

    fn remove(&self, name: Name) -> io::Result<()> {
        self.files().remove(&name);
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

/// A file, and what was written over it since. redb writes through a shared reference.
#[derive(Clone, Debug, Default)]
struct Layered(Arc<Mutex<Contents>>);

#[derive(Debug, Default)]
struct Contents {
    file: Option<File>,
    /// So much of the file still counts. What comes after it reads as zeros.
    kept: u64,
    len: u64,
    /// Whole blocks, by their number.
    written: BTreeMap<u64, Vec<u8>>,
}

impl Layered {
    fn over(file: File) -> io::Result<Self> {
        let len = file.metadata()?.len();
        Ok(Self(Arc::new(Mutex::new(Contents {
            file: Some(file),
            kept: len,
            len,
            written: BTreeMap::new(),
        }))))
    }

    fn contents(&self) -> MutexGuard<'_, Contents> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl StorageBackend for Layered {
    fn len(&self) -> Result<u64, BackendError> {
        Ok(self.contents().len)
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), BackendError> {
        Ok(self.contents().read(offset, out)?)
    }

    fn set_len(&self, len: u64) -> Result<(), BackendError> {
        self.contents().set_len(len);
        Ok(())
    }

    fn sync_data(&self) -> Result<(), BackendError> {
        Ok(())
    }

    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BackendError> {
        Ok(self.contents().write(offset, data)?)
    }
}

impl Contents {
    /// Reads from the file below, as if nothing had been written.
    fn read_file(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        out.fill(0);
        let left = self.kept.saturating_sub(offset);
        let there = usize::try_from(left).map_or(out.len(), |left| left.min(out.len()));
        match &self.file {
            Some(file) => file.read_exact_at(&mut out[..there], offset),
            None => Ok(()),
        }
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        if offset + size(out) > self.len {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.read_file(offset, out)?;
        let blocks = offset / BLOCK..(offset + size(out)).div_ceil(BLOCK);
        for (number, block) in self.written.range(blocks) {
            let start = number * BLOCK;
            let from = offset.max(start);
            let until = (offset + size(out)).min(start + BLOCK);
            out[place(from - offset)..place(until - offset)]
                .copy_from_slice(&block[place(from - start)..place(until - start)]);
        }
        Ok(())
    }

    fn write(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        let end = offset + size(data);
        for number in offset / BLOCK..end.div_ceil(BLOCK) {
            let start = number * BLOCK;
            if !self.written.contains_key(&number) {
                let mut block = vec![0; place(BLOCK)];
                self.read_file(start, &mut block)?;
                self.written.insert(number, block);
            }
            let block = self.written.get_mut(&number).expect("it was just added");
            let from = offset.max(start);
            let until = end.min(start + BLOCK);
            block[place(from - start)..place(until - start)]
                .copy_from_slice(&data[place(from - offset)..place(until - offset)]);
        }
        self.len = self.len.max(end);
        Ok(())
    }

    fn set_len(&mut self, len: u64) {
        self.kept = self.kept.min(len);
        self.len = len;
        self.written.split_off(&len.div_ceil(BLOCK));
        if let Some(block) = self.written.get_mut(&(len / BLOCK)) {
            block[place(len % BLOCK)..].fill(0);
        }
    }
}

fn size(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).expect("a length fits 64 bits")
}

fn place(number: u64) -> usize {
    usize::try_from(number).expect("a place in a buffer")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_are_read_back_and_the_file_stays_as_it_is() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("file");
        let first: Vec<u8> = (0..30_000_u32).map(|it| it.to_le_bytes()[0]).collect();
        std::fs::write(&path, &first).unwrap();
        for seed in 0..50 {
            let mut dice = colossal_core::testing::Dice(seed);
            let file = Layered::over(File::open(&path).unwrap()).unwrap();
            let mut right = first.clone();
            for _ in 0..200 {
                let start = dice.roll(40_000);
                let bytes = vec![dice.pick(&[1, 2, 3]); place(dice.roll(9_000))];
                let end = place(start) + bytes.len();
                match dice.roll(8) {
                    0 => {
                        file.set_len(start).unwrap();
                        right.resize(place(start), 0);
                    }
                    1..4 => {
                        file.write(start, &bytes).unwrap();
                        right.resize(right.len().max(end), 0);
                        right[place(start)..end].copy_from_slice(&bytes);
                    }
                    _ => {
                        let mut found = bytes;
                        let result = file.read(start, &mut found);
                        assert_eq!(result.is_ok(), end <= right.len(), "seed {seed}");
                        if result.is_ok() {
                            assert!(found == right[place(start)..end], "seed {seed}");
                        }
                    }
                }
                assert_eq!(file.len().unwrap(), size(&right), "seed {seed}");
            }
        }
        assert_eq!(std::fs::read(&path).unwrap(), first);
    }
}
