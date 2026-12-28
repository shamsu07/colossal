//! The author's files: the agent's own, and those that it is made of. If there are none yet, a first
//! agent is written, and the library for agents is fetched.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;
use std::{env, fs};

use serde::Deserialize;

use crate::arguments::Arguments;
use crate::ask;
use crate::clusters::DEV_FOLDER;
use crate::failure::{Failure, Result, UNCHANGED};
use crate::programs::{self, Bundler};
use crate::screen::{line, note};
use crate::shell;

/// It talks with a model.
const FIRST: &str = include_str!("../../../../sdk/examples/writer.ts");
/// What it needs beside our own library.
const ITS_PACKAGES: [&str; 2] = ["ai@^7.1.20", "@ai-sdk/anthropic@^4.0.128"];
const PACKAGE: &str = "{\n  \"private\": true,\n  \"type\": \"module\"\n}\n";
/// The library for agents of this version. Whoever built this program from its source has it beside it.
const LIBRARY: &str = "colossal.tgz";
const RELEASE: &str = concat!(
    "https://github.com/shamsu07/colossal/releases/download/v",
    env!("CARGO_PKG_VERSION"),
    "/colossal.tgz"
);
/// The address of a provider in the libraries for its models, and the tool that stands for it here.
const INSTEAD: &str = "https://api.anthropic.com=tool:anthropic";

pub(super) struct Project {
    file: PathBuf,
    /// Of the agent and of its program, after the file.
    pub(super) name: String,
    /// What it was made of the last time, and when each file was saved.
    files: BTreeMap<PathBuf, Option<SystemTime>>,
}

/// What the bundler says of a script.
#[derive(Default, Deserialize)]
pub(super) struct Script {
    /// Where it is.
    #[serde(skip)]
    pub(super) path: PathBuf,
    warnings: Vec<String>,
    files: Vec<PathBuf>,
    /// The tools that it names.
    pub(super) tools: Vec<String>,
}

impl Project {
    /// The project of this file. If something is missing, a person is asked once whether to get it.
    pub(super) fn open(arguments: &Arguments) -> Result<Self> {
        let file = PathBuf::from(arguments.value("FILE"));
        let name = file.file_stem().and_then(OsStr::to_str);
        let name = name.ok_or_else(|| {
            let what = format!("{} is no name for an agent", file.display());
            Failure::typing(what, "Call it agent.ts, for one.")
        })?;
        let project = Self {
            name: name.to_owned(),
            files: BTreeMap::from([(file.clone(), saved(&file))]),
            file: file.clone(),
        };
        if programs::is_script(&file) {
            return Ok(project);
        }
        let is_new = !file.exists();
        let has_library = Bundler::find(&file).is_ok();
        let shown = file.display();
        let question = match (is_new, has_library) {
            (false, true) => return Ok(project),
            (true, true) => format!("There is no {shown}. Write a first agent there?"),
            (true, false) => format!(
                "There is no {shown}. Write a first agent there, and get the libraries that it needs with npm?"
            ),
            (false, false) => {
                "The library for agents isn't installed here. Get it with npm?".to_owned()
            }
        };
        ask::confirm(arguments, &question)?;
        if is_new {
            begin_package()?;
            install(&ITS_PACKAGES)?;
            // It comes last, or a second try after a failure wouldn't know what is missing.
            write(&file, FIRST)?;
        } else {
            install(&[])?;
        }
        Ok(project)
    }

    /// The file, as a shell takes it.
    pub(super) fn shown(&self) -> String {
        let file = self.file.display().to_string();
        shell::quote(&file).unwrap_or_else(|| line(&file))
    }

    /// Makes the script that an engine loads.
    pub(super) fn bundle(&mut self) -> Result<Script> {
        // Whoever saves a file meanwhile is heard the next time.
        for (file, time) in &mut self.files {
            *time = saved(file);
        }
        if programs::is_script(&self.file) {
            return Ok(Script {
                path: self.file.clone(),
                ..Script::default()
            });
        }
        let path = Path::new(DEV_FOLDER).join("agent.js");
        let more = ["--json", "--instead", INSTEAD];
        let said = Bundler::find(&self.file)?.run(&self.file, &path, &more)?;
        let script: Script = serde_json::from_str(&said).map_err(|error| {
            let what = format!("the library for agents is of another version: {error}");
            Failure::here(what, "Install the one that belongs to this program.")
        })?;
        for warning in &script.warnings {
            note(warning.trim_end());
        }
        // Those of others don't change while someone writes an agent, and there are many.
        let own = script.files.iter();
        let own = own.filter(|file| {
            !file
                .components()
                .any(|part| part.as_os_str() == "node_modules")
        });
        let before = std::mem::take(&mut self.files);
        self.files = own
            .chain([&self.file])
            .map(|file| {
                let time = before.get(file).copied().unwrap_or_else(|| saved(file));
                (file.clone(), time)
            })
            .collect();
        Ok(Script { path, ..script })
    }

    /// Whether any of its files was saved since the script was made.
    pub(super) fn has_changed(&self) -> bool {
        self.files.iter().any(|(file, time)| saved(file) != *time)
    }

    /// An error of the agent, with the lines in its author's files if they can be found.
    pub(super) fn in_its_lines(&self, error: &str) -> String {
        if programs::is_script(&self.file) {
            return error.to_owned();
        }
        let map = Path::new(DEV_FOLDER).join("agent.js.map");
        let found = Bundler::find(&self.file).ok();
        let found = found.and_then(|bundler| bundler.lines(&map, error).ok());
        found.unwrap_or_else(|| error.to_owned())
    }
}

/// When a file was saved. None if it isn't there, as in the middle of a change.
fn saved(file: &Path) -> Option<SystemTime> {
    fs::metadata(file).and_then(|about| about.modified()).ok()
}

/// Without this file, npm would look for a project further up.
fn begin_package() -> Result<()> {
    let package = Path::new("package.json");
    if package.exists() {
        return Ok(());
    }
    write(package, PACKAGE)
}

fn write(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text).map_err(|error| {
        let what = format!("{} can't be written: {error}", path.display());
        Failure::here(what, "Go to a directory of yours.")
    })
}

/// Gets the library for agents, and these packages.
fn install(more: &[&str]) -> Result<()> {
    let beside = env::current_exe().ok();
    let beside = beside.map(|own| own.with_file_name(LIBRARY));
    let library = beside.filter(|file| file.exists());
    let library = library.unwrap_or_else(|| RELEASE.into());
    note("npm gets the libraries. That takes a moment.");
    // What packages want to run while they are installed isn't needed.
    let run = Command::new("npm")
        .args(["install", "--ignore-scripts", "--no-audit", "--no-fund"])
        .arg(library)
        .args(more)
        .stdin(Stdio::null())
        .output();
    let run = run.map_err(|error| {
        let what = format!("npm can't run: {error}");
        Failure::here(
            what,
            "Install Node.js 24 from https://nodejs.org, and try again.",
        )
    })?;
    if run.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&run.stderr);
    let what = format!("npm didn't get the libraries:\n{}", said.trim_end());
    Err(Failure::here(what, UNCHANGED))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_agent_gets_the_packages_that_it_was_tested_with() {
        let package = include_str!("../../../../sdk/package.json");
        for package_and_version in ITS_PACKAGES {
            let (name, version) = package_and_version.rsplit_once("@^").unwrap();
            let line = format!("\"{name}\": \"{version}\"");
            assert!(package.contains(&line), "{line}");
        }
    }
}
