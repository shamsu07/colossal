//! A file beside the journal. It says that the journal was begun in an empty directory, and may lack
//! what the node once promised to others.

use std::fs::{self, File};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use super::sync::{sync_all, sync_dir};
use crate::Result;

const TEXT: &str =
    "This machine began with an empty directory, and hasn't got everything from the others yet.\n";

#[derive(Debug)]
pub struct Mark(PathBuf);

impl Mark {
    /// The one that this directory has or could have.
    pub fn of(directory: &Path) -> Self {
        Self(directory.join("new"))
    }

    pub fn is_there(&self) -> Result<bool> {
        Ok(self.0.try_exists()?)
    }

    /// Returns when it is durable. Only then may the journal be made.
    pub fn set(&self) -> Result<()> {
        let mut file = File::create(&self.0)?;
        file.write_all(TEXT.as_bytes())?;
        sync_all(&file)?;
        sync_dir(&self.0)
    }

    pub fn remove(&self) -> Result<()> {
        match fs::remove_file(&self.0) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
            Ok(()) | Err(_) => sync_dir(&self.0),
        }
    }
}
