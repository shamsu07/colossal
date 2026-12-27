//! A disk in memory that can lose its power at any write, sync or change of a name. It then keeps
//! what was synced, and of the rest whatever chance decides: a name may be the old or the new one,
//! and each sector of each write is there or isn't.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use redb::{BackendError, Builder, Database, StorageBackend};

use crate::Result;
use crate::disk::{Disk, Name};
use crate::store::{Log, Memory, Store};

/// What a disk writes all of or nothing.
const SECTOR: usize = 512;

#[derive(Clone, Debug, Default)]
pub struct SimulatedDisk(Arc<Mutex<Contents>>);

#[derive(Debug, Default)]
struct Contents {
    names: Names,
    /// What the names were since the last sync, the oldest first. The first is durable.
    earlier_names: Vec<Names>,
    files: Vec<File>,
    operations: u64,
    /// The operation that finds no power, and with it all after it.
    cut_at: Option<u64>,
}

/// The place of each name's file.
type Names = BTreeMap<Name, usize>;

#[derive(Debug, Default)]
struct File {
    bytes: Vec<u8>,
    synced: Vec<u8>,
    unsynced: Vec<Change>,
}

#[derive(Debug)]
enum Change {
    Length(usize),
    Bytes(usize, Vec<u8>),
}

impl Store {
    /// As [`Store::open`], on a simulated disk.
    pub fn open_simulated(disk: &SimulatedDisk, log: Log, memory: Memory) -> Result<Self> {
        Self::open_on(Arc::new(disk.clone()), log, memory)
    }
}

impl SimulatedDisk {
    /// How many operations it has carried out.
    pub fn operations(&self) -> u64 {
        self.contents().operations
    }

    /// How many files there are.
    pub fn files(&self) -> usize {
        self.contents().names.len()
    }

    /// Cuts the power before the operation that comes after so many since the disk was made.
    pub fn cut_power_after(&self, operations: u64) {
        self.contents().cut_at = Some(operations);
    }

    /// The disk as the next start finds it if the power goes now, or went before.
    #[must_use]
    pub fn after_power_cut(&self, seed: u64) -> Self {
        let contents = self.contents();
        let mut dice = Dice(seed);
        let mut states = contents.earlier_names.clone();
        states.push(contents.names.clone());
        let names = states.swap_remove(dice.roll(states.len()));
        let files = contents.files.iter().map(|file| {
            let bytes = file.after_power_cut(&mut dice);
            File {
                synced: bytes.clone(),
                bytes,
                unsynced: Vec::new(),
            }
        });
        Self(Arc::new(Mutex::new(Contents {
            names,
            files: files.collect(),
            ..Contents::default()
        })))
    }

    fn contents(&self) -> MutexGuard<'_, Contents> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn powered(&self) -> io::Result<MutexGuard<'_, Contents>> {
        let contents = self.contents();
        if contents.cut_at.is_some_and(|at| contents.operations >= at) {
            return Err(io::Error::other("the power is out"));
        }
        Ok(contents)
    }

    /// For something that changes the disk.
    fn operate(&self) -> io::Result<MutexGuard<'_, Contents>> {
        let mut contents = self.powered()?;
        contents.operations += 1;
        Ok(contents)
    }

    fn change_names(&self, change: impl FnOnce(&mut Contents)) -> io::Result<()> {
        let mut contents = self.operate()?;
        let before = contents.names.clone();
        contents.earlier_names.push(before);
        change(&mut contents);
        Ok(())
    }
}

impl File {
    fn change(&mut self, change: Change) {
        change.make(&mut self.bytes, |_| true);
        self.unsynced.push(change);
    }

    fn after_power_cut(&self, dice: &mut Dice) -> Vec<u8> {
        let mut bytes = self.synced.clone();
        // Half of the time all of a write or none of it is there, as is usual.
        for change in &self.unsynced {
            match dice.roll(4) {
                0 => {}
                1 => change.make(&mut bytes, |_| true),
                _ => change.make(&mut bytes, |_| dice.roll(2) == 0),
            }
        }
        bytes
    }
}

impl Change {
    /// Makes the change to those sectors that `is_there` picks.
    fn make(&self, file: &mut Vec<u8>, mut is_there: impl FnMut(usize) -> bool) {
        match self {
            Self::Length(length) => {
                if is_there(0) {
                    file.resize(*length, 0);
                }
            }
            Self::Bytes(at, bytes) => {
                for (number, sector) in bytes.chunks(SECTOR).enumerate() {
                    if is_there(number) {
                        let start = at + number * SECTOR;
                        let end = start + sector.len();
                        file.resize(file.len().max(end), 0);
                        file[start..end].copy_from_slice(sector);
                    }
                }
            }
        }
    }
}

impl Disk for SimulatedDisk {
    fn open(&self, name: Name, builder: &Builder) -> Result<Database> {
        let known = self.powered()?.names.get(&name).copied();
        let place = if let Some(place) = known {
            place
        } else {
            self.change_names(|contents| {
                contents.names.insert(name, contents.files.len());
                contents.files.push(File::default());
            })?;
            self.contents().files.len() - 1
        };
        let disk = self.clone();
        Ok(builder.create_with_backend(OpenFile { disk, place })?)
    }

    fn has(&self, name: Name) -> io::Result<bool> {
        Ok(self.powered()?.names.contains_key(&name))
    }

    fn taken(&self, name: Name) -> io::Result<u64> {
        let contents = self.powered()?;
        let place = contents.names.get(&name).ok_or(io::ErrorKind::NotFound)?;
        Ok(contents.files[*place].bytes.len() as u64)
    }

    fn rename(&self, from: Name, to: Name) -> io::Result<()> {
        self.change_names(|contents| {
            if let Some(place) = contents.names.remove(&from) {
                contents.names.insert(to, place);
            }
        })
    }

    fn remove(&self, name: Name) -> io::Result<()> {
        self.change_names(|contents| {
            contents.names.remove(&name);
        })
    }

    fn sync(&self) -> io::Result<()> {
        self.operate()?.earlier_names.clear();
        Ok(())
    }
}

#[derive(Debug)]
struct OpenFile {
    disk: SimulatedDisk,
    place: usize,
}

fn place(number: u64) -> usize {
    usize::try_from(number).expect("a file in memory has places in memory")
}

impl StorageBackend for OpenFile {
    fn len(&self) -> Result<u64, BackendError> {
        let length = self.disk.powered()?.files[self.place].bytes.len();
        Ok(u64::try_from(length).expect("a length fits 64 bits"))
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), BackendError> {
        let start = place(offset);
        let contents = self.disk.powered()?;
        let bytes = contents.files[self.place]
            .bytes
            .get(start..start + out.len());
        out.copy_from_slice(bytes.ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?);
        Ok(())
    }

    fn set_len(&self, len: u64) -> Result<(), BackendError> {
        self.disk.operate()?.files[self.place].change(Change::Length(place(len)));
        Ok(())
    }

    fn sync_data(&self) -> Result<(), BackendError> {
        let file = &mut self.disk.operate()?.files[self.place];
        file.synced.clone_from(&file.bytes);
        file.unsynced.clear();
        Ok(())
    }

    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BackendError> {
        let change = Change::Bytes(place(offset), data.to_vec());
        self.disk.operate()?.files[self.place].change(change);
        Ok(())
    }
}

/// Numbers that are the same for the same seed.
struct Dice(u64);

impl Dice {
    /// A number below `sides`.
    fn roll(&mut self, sides: usize) -> usize {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^= mixed >> 31;
        usize::try_from(mixed >> 32).expect("32 bits fit") % sides
    }
}
