//! The directory that the state's files are in, which tests replace with one that loses its power.

use std::ffi::OsStr;
use std::fmt::Debug;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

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

    /// How many bytes of the disk a file takes up.
    fn taken(&self, name: Name) -> io::Result<u64>;

    /// Gives a file another name, whose own file goes.
    fn rename(&self, from: Name, to: Name) -> io::Result<()>;

    /// Deletes a file if it is there.
    fn remove(&self, name: Name) -> io::Result<()>;

    /// Returns when all names are durable. What is in the files is durable once redb committed it.
    fn sync(&self) -> io::Result<()>;
}

#[derive(Debug)]
pub(crate) struct Directory(pub(crate) PathBuf);

impl Name {
    fn file(self) -> &'static str {
        match self {
            Self::State => "state.redb",
            Self::Half => "state.half",
            Self::Whole => "state.whole",
        }
    }
}

impl Directory {
    pub(crate) fn path(&self, name: Name) -> PathBuf {
        self.0.join(name.file())
    }
}

impl Disk for Directory {
    fn open(&self, name: Name, builder: &Builder) -> Result<Database> {
        Ok(builder.create(self.path(name))?)
    }

    fn has(&self, name: Name) -> io::Result<bool> {
        self.path(name).try_exists()
    }

    fn taken(&self, name: Name) -> io::Result<u64> {
        // redb makes a file longer than what it has written to it.
        Ok(self.path(name).metadata()?.blocks() * 512)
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

/// Whether a file of the state has this name.
pub fn is_file(name: &OsStr) -> bool {
    let mut names = [Name::State, Name::Half, Name::Whole].into_iter();
    names.any(|it| name == it.file())
}

/// Copies the files that the state of a machine is in, while nobody has it open. Returns when they are
/// durable. A copy from another machine is one of them if the log starts after it already.
pub fn copy_files(from: &Path, to: &Path) -> io::Result<()> {
    let [from, to] = [from, to].map(|it| Directory(it.to_owned()));
    for name in [Name::State, Name::Whole] {
        if from.has(name)? {
            fs::copy(from.path(name), to.path(name))?;
            File::open(to.path(name))?.sync_all()?;
        }
    }
    to.sync()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_takes_up_no_more_than_what_was_written_to_it() {
        let directory = tempfile::tempdir().unwrap();
        let disk = Directory(directory.path().to_owned());
        fs::write(disk.path(Name::State), [1; 10_000]).unwrap();
        let file = File::options()
            .write(true)
            .open(disk.path(Name::State))
            .unwrap();
        file.set_len(1 << 30).unwrap();
        let taken = disk.taken(Name::State).unwrap();
        assert!((10_000..1 << 20).contains(&taken), "{taken}");
    }
}
