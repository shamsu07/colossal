//! The directory that the state's files are in, which tests replace with one that loses its power.

use std::fmt::Debug;
use std::fs::{self, File};
use std::io;
use std::path::PathBuf;

use redb::{Builder, Database};

use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Name {
    /// The state. Whatever has this name is whole.
    State,
    /// A file that is being written, and worth nothing after a crash.
    Half,
    /// A whole copy from a peer, which counts once the log says so.
    Whole,
}

pub(crate) trait Disk: Debug + Send + Sync {
    /// Opens a file, which it makes if there is none.
    fn open(&self, name: Name, builder: &Builder) -> Result<Database>;

    fn has(&self, name: Name) -> io::Result<bool>;

    /// Gives a file another name, whose own file goes.
    fn rename(&self, from: Name, to: Name) -> io::Result<()>;

    /// Deletes a file if it is there.
    fn remove(&self, name: Name) -> io::Result<()>;

    /// Returns when all names are durable. What is in the files is durable once redb committed it.
    fn sync(&self) -> io::Result<()>;
}

#[derive(Debug)]
pub(crate) struct Directory(pub(crate) PathBuf);

impl Directory {
    fn path(&self, name: Name) -> PathBuf {
        self.0.join(match name {
            Name::State => "state.redb",
            Name::Half => "state.half",
            Name::Whole => "state.whole",
        })
    }
}

impl Disk for Directory {
    fn open(&self, name: Name, builder: &Builder) -> Result<Database> {
        Ok(builder.create(self.path(name))?)
    }

    fn has(&self, name: Name) -> io::Result<bool> {
        self.path(name).try_exists()
    }

    fn rename(&self, from: Name, to: Name) -> io::Result<()> {
        fs::rename(self.path(from), self.path(to))
    }

    fn remove(&self, name: Name) -> io::Result<()> {
        match fs::remove_file(self.path(name)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            Ok(()) | Err(_) => Ok(()),
        }
    }

    fn sync(&self) -> io::Result<()> {
        File::open(&self.0)?.sync_all()
    }
}
