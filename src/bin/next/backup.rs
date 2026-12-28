//! `colossal backup DIR COPY` copies what a stopped machine keeps, for the day on which all machines
//! are gone. `docs/keeping.md` says when that is of use.

use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};

use colossal_node::{Error, back_up};
use serde::Serialize;

use crate::arguments::Arguments;
use crate::failure::{Failure, Result, put_redb_plainly};
use crate::screen::Screen;
use crate::serve::lock;
use crate::settings::{CLUSTER_KEY, DATA, Machine};
use crate::shell::suggest;
use crate::time::away;

#[derive(Serialize)]
struct Made {
    machine: u16,
    copy: PathBuf,
    /// When the last thing in it happened, in milliseconds since 1970. None if nothing ever did.
    until: Option<u64>,
    #[serde(skip)]
    again: Option<String>,
}

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let machine = Machine::open(Path::new(arguments.value("DIR")))?;
    let copy = Path::new(arguments.value("COPY"));
    let _held = hold(&machine)?;
    put_redb_plainly();
    let data = machine.path(DATA);
    let kept = back_up(&data, copy).map_err(|error| explain(&error, &data, copy))?;
    let until = kept.time().map_err(|error| explain(&error, &data, copy))?;
    let made = Made {
        machine: machine.settings.machine,
        copy: copy.to_owned(),
        until: until.map(|time| time.0),
        again: suggest(arguments, "serve", arguments.value("DIR"), None),
    };
    screen.show(&made, ToString::to_string);
    Ok(())
}

/// Keeps a machine from starting as long as the file is there.
pub(crate) fn hold(machine: &Machine) -> Result<File> {
    lock(machine).map_err(|failure| {
        if machine.path(DATA).is_dir() {
            let next =
                "Stop it first. The others go on, and it catches up when you start it again.";
            Failure {
                next: next.into(),
                ..failure
            }
        } else {
            failure
        }
    })
}

fn explain(error: &Error, data: &Path, copy: &Path) -> Failure {
    let (data, copy) = (data.display(), copy.display());
    match error {
        Error::NotWhole => Failure::here(
            "this machine doesn't have everything yet: the others are still filling its disk",
            "Copy another machine, or start this one and wait until `colossal status` says that all is \
             well.",
        ),
        Error::Blank => Failure::here(
            "this machine has never run, so there is nothing to copy",
            "`colossal serve` starts it.",
        ),
        Error::Occupied => Failure::here(
            format!("there is something in {copy} already"),
            "Take another name. This never changes or deletes what is there.",
        ),
        error => Failure::here(
            format!("{data} can't be copied to {copy}: {error}"),
            "There is no copy now, and the machine's data is as it was.",
        ),
    }
}

impl fmt::Display for Made {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine, copy, .. } = self;
        let copy = copy.display();
        writeln!(
            formatter,
            "What machine {machine} keeps is copied to {copy}, and the copy is checked."
        )?;
        match self.until {
            Some(until) => writeln!(
                formatter,
                "The last thing in it happened {}. Nothing that came later is in the copy.",
                away(until)
            )?,
            None => writeln!(formatter, "Nothing has happened there yet.")?,
        }
        if let Some(again) = &self.again {
            writeln!(formatter, "\nStart the machine again:\n\n  {again}")?;
        }
        write!(
            formatter,
            "\nWhoever has the copy can read all messages. The keys of your tools are in it, too, but only \
             `{CLUSTER_KEY}` opens them.\nThat file isn't in the copy. It is in the directories that \
             `colossal init` made, so keep those as well, in another place."
        )
    }
}
