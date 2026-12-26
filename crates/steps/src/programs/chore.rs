//! Work on the files of starts, which waits for a disk.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::PathBuf;
use std::time::SystemTime;

use colossal_core::Digest;
use colossal_worker::Start;
use sha2::{Digest as _, Sha256};

use super::files::FileName;
use super::{Fault, MakingId};
use crate::steps::Ticket;

/// The caller runs it on a thread of its own, beside any other, and gives the result to
/// [`Steps::did`](crate::Steps::did).
#[derive(Debug)]
pub struct Chore(pub(super) Work);

#[derive(Debug)]
pub(super) enum Work {
    Look(Look),
    Save(Save),
    Remove(PathBuf),
    /// Finds out whether a program failed for what it began with.
    Check(Ticket, Start),
}

/// Looks for the file of a start.
#[derive(Debug)]
pub(super) struct Look {
    pub(super) id: MakingId,
    pub(super) folder: PathBuf,
    /// The hash so far, of all but the text.
    pub(super) hash: Sha256,
    pub(super) text: String,
    /// What the start has to be. None if that isn't known yet, and then no file is good enough.
    pub(super) start: Option<Digest>,
}

/// Keeps a new start in its file.
#[derive(Debug)]
pub(super) struct Save {
    pub(super) id: MakingId,
    pub(super) folder: PathBuf,
    pub(super) name: FileName,
    pub(super) memory: Vec<u8>,
    pub(super) start: Option<Digest>,
}

/// What came of a chore.
#[derive(Debug)]
pub struct Did(pub(super) Outcome);

#[derive(Debug)]
pub(super) enum Outcome {
    Looked {
        id: MakingId,
        name: FileName,
        text: String,
        found: Option<Found>,
    },
    Saved {
        id: MakingId,
        name: FileName,
        saved: Result<Found, Fault>,
    },
    Removed,
    Checked(Ticket, Health),
}

/// What a start's file is like now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Health {
    Whole,
    Damaged,
}

/// A start whose file is as it should be.
#[derive(Debug)]
pub(super) struct Found {
    pub(super) start: Start,
    pub(super) digest: Digest,
    pub(super) bytes: u64,
}

impl Chore {
    pub fn run(self) -> Did {
        Did(match self.0 {
            Work::Look(look) => look.run(),
            Work::Save(save) => {
                let (id, name) = (save.id, save.name);
                let saved = save.run();
                Outcome::Saved { id, name, saved }
            }
            Work::Remove(path) => {
                // If it stays, the next process finds it and counts it.
                let _ = fs::remove_file(path);
                Outcome::Removed
            }
            Work::Check(ticket, start) => {
                let is_whole = start.is_whole().unwrap_or(false);
                let health = if is_whole {
                    Health::Whole
                } else {
                    Health::Damaged
                };
                Outcome::Checked(ticket, health)
            }
        })
    }
}

impl Look {
    fn run(self) -> Outcome {
        let hash = self.hash.chain_update(&self.text).finalize();
        let name = FileName(Digest(hash.into()));
        let path = name.path(&self.folder);
        // Whatever is wrong with the file, the start is made again.
        let found = self.start.and_then(|start| find(&path, start).ok()?);
        Outcome::Looked {
            id: self.id,
            name,
            text: self.text,
            found,
        }
    }
}

/// None if the file isn't what it should be.
fn find(path: &PathBuf, start: Digest) -> io::Result<Option<Found>> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut piece = vec![0; 1 << 20];
    let mut bytes = 0;
    loop {
        let len = file.read(&mut piece)?;
        if len == 0 {
            break;
        }
        hash.update(&piece[..len]);
        bytes += len as u64;
    }
    if Digest(hash.finalize().into()) != start {
        return Ok(None);
    }
    // So that the next process knows which files were used last. It is no loss if it doesn't.
    let _ = file.set_modified(SystemTime::now());
    Ok(Some(Found {
        start: Start::new(file, start),
        digest: start,
        bytes,
    }))
}

impl Save {
    fn run(self) -> Result<Found, Fault> {
        let digest = Digest(Sha256::digest(&self.memory).into());
        if self.start.is_some_and(|start| start != digest) {
            return Err(Fault::OtherStart);
        }
        let path = self.name.path(&self.folder);
        // Two that save the same start don't meet. The file isn't synced: one that a power failure
        // left damaged is noticed by its hash.
        let new = path.with_extension(format!("{}.new", self.id.0));
        fs::write(&new, &self.memory)?;
        fs::rename(&new, &path)?;
        let file = File::open(&path)?;
        Ok(Found {
            start: Start::new(file, digest),
            digest,
            bytes: self.memory.len() as u64,
        })
    }
}
