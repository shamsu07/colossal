//! A backup: the files of a machine that doesn't run, without its history, and a note of their sizes
//! and the last record.
//!
//! A log that lacks its end looks like one whose last write a power cut left unfinished. So without the
//! note nobody could tell that a backup was cut short on its way to another place.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{ErrorKind, Write as _};
use std::path::Path;

use colossal_core::RecordNumber;
use colossal_store::copy_files;

use super::fill::{fill, names};
use super::{Kept, journal_in};
use crate::log::JOURNAL;
use crate::newcomer::is_new;
use crate::{Error, Result};

pub(super) const NOTE: &str = "backup.txt";

/// Copies what a machine needs to go on into a directory that is empty or isn't there, and checks the
/// copy. The machine must not run, and must have everything that it ever promised to keep. If this is
/// interrupted, it can be done again.
pub fn back_up(machine: &Path, copy: &Path) -> Result<Kept> {
    if is_new(machine)? {
        return Err(Error::NotWhole);
    }
    let journal = journal_in(machine)?;
    fill(copy, |inside| {
        journal.copy(&inside.join(JOURNAL))?;
        copy_files(machine, inside)?;
        let kept = Kept::open(inside)?;
        let mut file = File::create_new(inside.join(NOTE))?;
        file.write_all(note(inside, kept.last())?.as_bytes())?;
        file.sync_all()?;
        Ok(kept)
    })
}

/// Whether [`back_up`] made it. It can have lost anything but its note since.
pub fn is_backup(directory: &Path) -> bool {
    directory.join(NOTE).exists()
}

impl Kept {
    /// Reads a backup, as [`open`](Self::open) does. An error also means that it isn't what
    /// [`back_up`] made.
    pub fn open_backup(directory: &Path) -> Result<Self> {
        let right = match fs::read(directory.join(NOTE)) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(Error::NoBackup),
            right => right?,
        };
        let kept = match Self::open(directory) {
            Err(Error::Blank) => return Err(Error::NoBackup),
            kept => kept?,
        };
        if note(directory, kept.last())?.as_bytes() != right {
            return Err(Error::CutShort(kept.last()));
        }
        Ok(kept)
    }
}

/// What is in this directory. Files that others put there don't matter.
fn note(directory: &Path, RecordNumber(last): RecordNumber) -> Result<String> {
    let mut note = format!("A backup that `colossal backup` made, through record {last}.\n");
    let mut names = names(directory)?;
    names.retain(|name| name == JOURNAL || colossal_store::is_file(name));
    names.sort();
    for name in names {
        let bytes = fs::metadata(directory.join(&name))?.len();
        writeln!(note, "{} {bytes}", name.display()).expect("a text takes any text");
    }
    Ok(note)
}
