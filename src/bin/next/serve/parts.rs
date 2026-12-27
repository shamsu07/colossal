//! The other files of Colossal: the programs that a machine starts, and the engine. They lie beside
//! this program. In a checkout that was only built, the engine is still where it was made.

use std::path::{Path, PathBuf};
use std::{env, fs};

use crate::failure::{Failure, Result};

/// From `target/debug` or `target/release`.
const CHECKOUT: &str = "../../engine/target";

pub(crate) struct Parts {
    pub(crate) worker: PathBuf,
    pub(crate) gateway: PathBuf,
    pub(crate) door: PathBuf,
    pub(crate) engine: PathBuf,
    pub(crate) adapter: PathBuf,
}

impl Parts {
    pub(crate) fn find() -> Result<Self> {
        let own = env::current_exe().and_then(fs::canonicalize);
        let own = own.map_err(|error| {
            let what = format!("this program can't find itself: {error}");
            Failure::here(what, "Start it by its whole path.")
        })?;
        Self::beside(own.parent().unwrap_or(Path::new("/")))
    }

    fn beside(folder: &Path) -> Result<Self> {
        let find = |name: &str| {
            let places = [folder.join(name), folder.join(CHECKOUT).join(name)];
            places
                .into_iter()
                .find(|place| place.is_file())
                .ok_or_else(|| {
                    let what = format!("a part of Colossal is missing: {name}");
                    let folder = folder.display();
                    Failure::here(what, format!("Unpack the whole release into {folder}."))
                })
        };
        Ok(Self {
            worker: find("worker")?,
            gateway: find("gateway")?,
            door: find("door")?,
            engine: find("engine.wasm")?,
            adapter: find("adapter.js")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_part_is_named() {
        let root = tempfile::tempdir().unwrap();
        let programs = root.path().join("target/debug");
        fs::create_dir_all(&programs).unwrap();
        for name in ["worker", "gateway", "door"] {
            fs::write(programs.join(name), "").unwrap();
        }
        let failure = Parts::beside(&programs).err().unwrap();
        assert!(failure.what.ends_with(": engine.wasm"), "{failure}");
        let engine = root.path().join("engine/target");
        fs::create_dir_all(&engine).unwrap();
        for name in ["engine.wasm", "adapter.js"] {
            fs::write(engine.join(name), "").unwrap();
        }
        assert!(Parts::beside(&programs).is_ok());
    }
}
