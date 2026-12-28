//! `colossal check DIR` reads all that a stopped machine or a backup has, and says whether it can be
//! gone on with. It changes nothing.

use std::fmt;
use std::path::{Path, PathBuf};

use colossal_node::{Error, Kept, is_new};
use serde::Serialize;

use crate::arguments::Arguments;
use crate::failure::{Failure, Result, put_redb_plainly};
use crate::screen::Screen;
use crate::serve::lock;
use crate::settings::{self, DATA, Machine};
use crate::time::away;

#[derive(Serialize)]
struct Checked {
    directory: PathBuf,
    /// The files of a machine can't show whether the end of its log is missing. Those of a backup can.
    is_backup: bool,
    /// The last thing that happened there.
    record: u64,
    /// When that was, in milliseconds since 1970. None if nothing ever did.
    until: Option<u64>,
    /// Whether the other machines were still filling it.
    is_new: bool,
}

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let directory = Path::new(arguments.value("DIR"));
    put_redb_plainly();
    let checked = if directory.join(settings::FILE).exists() {
        let machine = Machine::open(directory)?;
        let _held = lock(&machine)?;
        let data = machine.path(DATA);
        let read = Kept::open(&data).and_then(|kept| Ok((kept, is_new(&data)?)));
        read.and_then(|(kept, is_new)| Checked::new(directory, &kept, false, is_new))
            .map_err(|error| explain_machine(&error, directory))?
    } else {
        Kept::open_backup(directory)
            .and_then(|kept| Checked::new(directory, &kept, true, false))
            .map_err(|error| explain_backup(&error, directory))?
    };
    screen.show(&checked, ToString::to_string);
    Ok(())
}

impl Checked {
    fn new(
        directory: &Path,
        kept: &Kept,
        is_backup: bool,
        is_new: bool,
    ) -> colossal_node::Result<Self> {
        Ok(Self {
            directory: directory.to_owned(),
            is_backup,
            record: kept.last().0,
            until: kept.time()?.map(|time| time.0),
            is_new,
        })
    }
}

fn explain_machine(error: &Error, directory: &Path) -> Failure {
    if matches!(error, Error::Blank) {
        let next = "`colossal serve` starts it.";
        return Failure::here(
            "this machine has never run, so there is nothing to check",
            next,
        );
    }
    Failure::here(
        format!("{} can't be used: {error}", directory.display()),
        "If the disk itself is well and the other machines run, empty this one's `data` directory and \
         start it. They fill it again. Otherwise go on with a backup.",
    )
}

fn explain_backup(error: &Error, directory: &Path) -> Failure {
    Failure::here(
        format!("{} can't be used: {error}", directory.display()),
        "Give the directory of a machine, or one that `colossal backup` made. If this is one, bring the \
         whole copy here again, or make another one.",
    )
}

impl fmt::Display for Checked {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let directory = self.directory.display();
        if self.is_backup {
            writeln!(
                formatter,
                "{directory} has all that `colossal backup` put there."
            )?;
        } else {
            writeln!(
                formatter,
                "What is in {directory} can be read, and fits together."
            )?;
        }
        match self.until {
            Some(until) => write!(
                formatter,
                "The last thing in it happened {}, as record {}.",
                away(until),
                self.record
            ),
            None => write!(formatter, "Nothing has happened there yet."),
        }?;
        if !self.is_backup {
            write!(
                formatter,
                "\nIf the machine had saved more than that, its files can't show it."
            )?;
        }
        if self.is_new {
            write!(
                formatter,
                "\nIt doesn't have everything yet: the other machines were still filling it."
            )?;
        }
        Ok(())
    }
}
