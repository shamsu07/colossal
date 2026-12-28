//! Puts a program into a cluster and takes a new version back: `colossal deploy` and `rollback`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use colossal_door::form;
use colossal_door::view::{Done, Program, Versions};
use ureq::http::Method;

use crate::arguments::Arguments;
use crate::client::{Address, Change, Client};
use crate::failure::{Failure, Kind, Result, UNCHANGED};
use crate::screen::{Screen, line, note};
use crate::shell::suggest;

/// It comes with the library for agents.
const BUNDLER: &str = "colossal-bundle";

pub(crate) fn deploy(arguments: &Arguments, screen: Screen) -> Result<()> {
    let file = Path::new(arguments.value("FILE"));
    let name = arguments
        .get("--name")
        .or_else(|| file.file_stem()?.to_str());
    let name = name.ok_or_else(|| {
        let what = format!("{} is no name for a program", file.display());
        Failure::typing(what, "Say one with `--name NAME`.")
    })?;
    let place = arguments.get("--in");
    let address = Address::new(["programs", name]).inside(place);
    let client = Client::open(arguments)?;
    let done: Done = client.make(&put(address.clone(), file)?)?;
    let now: Versions = client.get(&address)?;
    screen.show(&now.program, |Program { version, agents, .. }| {
        let shown = line(name);
        if *version < done.record {
            return format!("{shown} has this text already, in version {version}. {UNCHANGED}");
        }
        let (what, command, does) = match agents {
            0 => (
                format!("{shown} is there, as version {version}."),
                "send AGENT TEXT --program",
                "makes an agent that runs it",
            ),
            count => (
                format!(
                    "{shown} is now version {version}, and {count} agents run it from their next turn on."
                ),
                "rollback",
                "takes it back",
            ),
        };
        match suggest(arguments, command, name, place) {
            Some(command) => format!("{what} `{command}` {does}."),
            None => what,
        }
    });
    Ok(())
}

pub(crate) fn rollback(arguments: &Arguments, screen: Screen) -> Result<()> {
    let name = arguments.value("PROGRAM");
    let place = arguments.get("--in");
    let client = Client::open(arguments)?;
    let Versions { program, versions } =
        client.get(&Address::new(["programs", name]).inside(place))?;
    let older = versions.iter().map(|it| it.version);
    let older = older.filter(|version| *version < program.version).max();
    let version = match (arguments.get("--to"), older) {
        (Some(version), _) => version.parse().map_err(|_| {
            Failure::typing("--to takes the number of a version", "`deploy` says it.")
        })?,
        (None, Some(older)) => older,
        (None, None) => {
            let what = format!("{name} has no version before {}", program.version);
            let next = "An old one is kept for two weeks. Deploy its file again.";
            return Err(Failure::new(Kind::Missing, what, next));
        }
    };
    let address = Address::new(["programs", name, "current"]).inside(place);
    let form = form::Version { version };
    let done: Done = client.make(&Change::with(Method::PUT, address, &form))?;
    screen.show(&done, |_| {
        let shown = line(name);
        let what =
            format!("{shown} is version {version} again, from the next turn of its agents on.");
        let undo = format!("rollback --to {}", program.version);
        match suggest(arguments, &undo, name, place) {
            Some(command) => format!("{what} `{command}` undoes that."),
            None => what,
        }
    });
    Ok(())
}

/// A new version of a program, with the script of this file.
pub(crate) fn put(address: Address, file: &Path) -> Result<Change> {
    Ok(Change {
        body: script(file)?,
        ..Change::new(Method::PUT, address)
    })
}

/// The one script that an engine loads. A `.js` file is one, and anything else is made into one.
fn script(file: &Path) -> Result<Vec<u8>> {
    if file.extension() == Some(OsStr::new("js")) {
        return read(file);
    }
    if !file.exists() {
        return read(file);
    }
    let (project, bundler) = bundler(file)?;
    let stem = file.file_stem().unwrap_or(OsStr::new("agent"));
    let out = project.join("dist").join(stem).with_extension("js");
    let run = Command::new(&bundler)
        .arg(file)
        .arg("--out")
        .arg(&out)
        .output();
    let run = run.map_err(|error| {
        let what = format!("{} can't run: {error}", bundler.display());
        Failure::here(what, "It needs Node.js 24.")
    })?;
    let said = String::from_utf8_lossy(&run.stderr);
    if !run.status.success() {
        let what = format!(
            "{} can't be a program:\n{}",
            file.display(),
            said.trim_end()
        );
        return Err(Failure::here(what, UNCHANGED));
    }
    // Its warnings.
    if !said.is_empty() {
        note(said.trim_end());
    }
    read(&out)
}

fn read(file: &Path) -> Result<Vec<u8>> {
    fs::read(file).map_err(|error| {
        let what = format!("{} can't be read: {error}", file.display());
        Failure::here(what, UNCHANGED)
    })
}

/// The bundler that a file's project has, and the project's directory.
fn bundler(file: &Path) -> Result<(PathBuf, PathBuf)> {
    let here = env::current_dir().unwrap_or_default().join(file);
    let folders = here.ancestors().skip(1);
    let mut projects = folders.map(|folder| {
        let bundler = folder.join("node_modules/.bin").join(BUNDLER);
        (folder.to_owned(), bundler)
    });
    projects
        .find(|(_, bundler)| bundler.exists())
        .ok_or_else(|| {
            let what = format!(
                "no `{BUNDLER}` is there to make a script of {}",
                file.display()
            );
            Failure::here(
                what,
                "Install the library for agents beside it, or give the `.js` that it made.",
            )
        })
}
