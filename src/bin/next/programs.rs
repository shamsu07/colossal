//! Puts a program into a cluster and takes a new version back: `colossal deploy` and `rollback`.

use std::ffi::OsStr;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs, io};

use colossal_door::form;
use colossal_door::view::{Done, Program, Versions};
use ureq::http::Method;

use crate::arguments::Arguments;
use crate::client::{Address, Change, Client};
use crate::failure::{Failure, Kind, Result, UNCHANGED};
use crate::screen::{Screen, line, note};
use crate::shell::suggest;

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

/// The one script that an engine loads. Anything that isn't one is made into one.
fn script(file: &Path) -> Result<Vec<u8>> {
    if is_script(file) || !file.exists() {
        return read(file);
    }
    let bundler = Bundler::find(file)?;
    let stem = file.file_stem().unwrap_or(OsStr::new("agent"));
    let out = bundler.project.join("dist").join(stem).with_extension("js");
    bundler.run(file, &out, &[])?;
    read(&out)
}

/// Whether an engine loads this file as it is.
pub(crate) fn is_script(file: &Path) -> bool {
    file.extension() == Some(OsStr::new("js"))
}

fn read(file: &Path) -> Result<Vec<u8>> {
    fs::read(file).map_err(|error| {
        let what = format!("{} can't be read: {error}", file.display());
        Failure::here(what, UNCHANGED)
    })
}

/// Makes one script of an agent and all that it imports. It comes with the library for agents.
pub(crate) struct Bundler {
    program: PathBuf,
    /// The directory of the project that has it.
    project: PathBuf,
}

impl Bundler {
    /// The one that a file's project has.
    pub(crate) fn find(file: &Path) -> Result<Self> {
        let here = env::current_dir().unwrap_or_default().join(file);
        let folders = here.ancestors().skip(1);
        let mut all = folders.map(|folder| Self {
            program: folder.join("node_modules/.bin").join(BUNDLER),
            project: folder.to_owned(),
        });
        all.find(|bundler| bundler.program.exists()).ok_or_else(|| {
            let file = file.display();
            let what = format!("no `{BUNDLER}` is there to make a script of {file}");
            Failure::here(
                what,
                "Install the library for agents beside it, or give the `.js` that it made.",
            )
        })
    }

    /// Writes the script of this file, and returns what the bundler prints.
    pub(crate) fn run(&self, file: &Path, out: &Path, more: &[&str]) -> Result<String> {
        let mut command = Command::new(&self.program);
        command.arg(file).arg("--out").arg(out).args(more);
        let run = command.output().map_err(|error| self.cant_run(&error))?;
        let said = String::from_utf8_lossy(&run.stderr);
        if !run.status.success() {
            let (file, said) = (file.display(), said.trim_end());
            let what = format!("{file} can't be a program:\n{said}");
            return Err(Failure::here(what, UNCHANGED));
        }
        // Its warnings.
        if !said.is_empty() {
            note(said.trim_end());
        }
        Ok(String::from_utf8_lossy(&run.stdout).into_owned())
    }

    /// An error of a script, with the lines in its author's files. `map` was written beside the script.
    pub(crate) fn lines(&self, map: &Path, error: &str) -> io::Result<String> {
        let mut command = Command::new(&self.program);
        command.arg("--lines").arg(map);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.stderr(Stdio::null()).spawn()?;
        if let Some(mut input) = child.stdin.take() {
            input.write_all(error.as_bytes())?;
        }
        let run = child.wait_with_output()?;
        if !run.status.success() {
            return Err(io::Error::other("the map can't be read"));
        }
        String::from_utf8(run.stdout).map_err(io::Error::other)
    }

    fn cant_run(&self, error: &io::Error) -> Failure {
        let what = format!("{} can't run: {error}", self.program.display());
        Failure::here(what, "It needs Node.js 24.")
    }
}
