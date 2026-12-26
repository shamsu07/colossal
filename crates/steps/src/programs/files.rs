//! The files of the starts that this machine has made. When they take too much room, the ones that
//! were used the longest time ago go.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use std::{fs, io};

use colossal_core::Digest;

/// Says what a start was made of: the hash of the engine, the adapter and the program's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct FileName(pub(super) Digest);

#[derive(Debug)]
pub(super) struct Files {
    folder: PathBuf,
    /// The most bytes for all of them.
    most: u64,
    kept: BTreeMap<FileName, Kept>,
    bytes: u64,
    /// Counts the uses.
    uses: u64,
}

#[derive(Debug)]
struct Kept {
    bytes: u64,
    /// The number of the last use.
    used: u64,
}

impl FileName {
    pub(super) fn path(self, folder: &Path) -> PathBuf {
        folder.join(self.to_string())
    }

    fn of(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        let mut digest = [0; 32];
        if name.len() != 2 * digest.len() || !name.is_ascii() {
            return None;
        }
        for (place, byte) in digest.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&name[2 * place..2 * place + 2], 16).ok()?;
        }
        Some(Self(Digest(digest)))
    }
}

impl std::fmt::Display for FileName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0
            .0
            .iter()
            .try_for_each(|byte| write!(formatter, "{byte:02x}"))
    }
}

impl Files {
    /// Finds what an earlier process has left. The folder belongs to this alone, so whatever else is
    /// in it is a file that was never finished.
    pub(super) fn open(folder: PathBuf, most: u64) -> io::Result<Self> {
        fs::create_dir_all(&folder)?;
        let mut found: Vec<(SystemTime, FileName, u64)> = Vec::new();
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let about = entry.metadata()?;
            match FileName::of(&entry.path()) {
                Some(name) => found.push((about.modified()?, name, about.len())),
                None => fs::remove_file(entry.path())?,
            }
        }
        found.sort_unstable();
        let mut files = Self {
            folder,
            most,
            kept: BTreeMap::new(),
            bytes: 0,
            uses: 0,
        };
        for (_, name, bytes) in found {
            files.keep(name, bytes);
        }
        Ok(files)
    }

    pub(super) fn folder(&self) -> &Path {
        &self.folder
    }

    /// Counts a file that is there now, and that is used now.
    pub(super) fn keep(&mut self, name: FileName, bytes: u64) {
        self.uses += 1;
        let used = self.uses;
        let before = self.kept.insert(name, Kept { bytes, used });
        self.bytes += bytes;
        self.bytes -= before.map_or(0, |before| before.bytes);
    }

    pub(super) fn touch(&mut self, name: FileName) {
        self.uses += 1;
        if let Some(kept) = self.kept.get_mut(&name) {
            kept.used = self.uses;
        }
    }

    /// The files that have to go now, but never the one that was used last.
    pub(super) fn take_surplus(&mut self) -> Vec<FileName> {
        let mut surplus = Vec::new();
        while self.bytes > self.most && self.kept.len() > 1 {
            let least = self.kept.iter().min_by_key(|(_, kept)| kept.used);
            let Some((&name, _)) = least else { break };
            self.bytes -= self.kept.remove(&name).map_or(0, |kept| kept.bytes);
            surplus.push(name);
        }
        surplus
    }
}
