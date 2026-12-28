//! What a file for `colossal apply` says: a boundary, and by name all that is to be in it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use colossal_core::Right;
use colossal_door::Limits;
use colossal_door::view::{Door, Tool};
use serde::Deserialize;

use crate::failure::{Failure, Result, UNCHANGED};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Wanted {
    pub(super) limits: Limits,
    /// The variable of the environment that has each key. A key is in no file.
    pub(super) keys: BTreeMap<String, String>,
    pub(super) tools: BTreeMap<String, Tool>,
    /// Tools of the boundary around this one, which it may use.
    pub(super) hand: Vec<String>,
    /// Their files, from that of this text.
    pub(super) programs: BTreeMap<String, PathBuf>,
    pub(super) people: BTreeMap<String, Vec<Right>>,
    pub(super) boundaries: BTreeMap<String, Wanted>,
    /// Those that are open for messages between what is directly inside, and in and out.
    pub(super) doors: Vec<Door>,
}

pub(super) fn read(path: &Path) -> Result<Wanted> {
    let text = fs::read_to_string(path).map_err(|error| {
        let what = format!("{} can't be read: {error}", path.display());
        Failure::here(what, UNCHANGED)
    })?;
    let mut wanted: Wanted = toml::from_str(&text).map_err(|error| {
        let what = format!("{} has a mistake: {error}", path.display());
        Failure::here(what.trim_end(), UNCHANGED)
    })?;
    wanted.find_programs(path.parent().unwrap_or(Path::new("")));
    Ok(wanted)
}

impl Wanted {
    fn find_programs(&mut self, folder: &Path) {
        for file in self.programs.values_mut() {
            *file = folder.join(&*file);
        }
        for inner in self.boundaries.values_mut() {
            inner.find_programs(folder);
        }
    }
}
