//! `colossal restore COPY DIR` puts a backup into a machine of a new cluster, after the old one was
//! lost. `docs/keeping.md` goes through all of it.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use colossal::server::opens_tool_keys;
use colossal_door::Hash;
use colossal_node::{Error, NodeId};
use serde::Serialize;

use crate::arguments::Arguments;
use crate::failure::{Failure, Result, put_redb_plainly};
use crate::screen::Screen;
use crate::serve::{FIRST, first_person, lock};
use crate::settings::{CLUSTER_KEY, DATA, Machine};
use crate::time::away;

#[derive(Serialize)]
struct Restored {
    machine: u16,
    copy: PathBuf,
    /// The last record of the copy. It is the same on all machines, or they have different copies.
    record: u64,
    /// When that was, in milliseconds since 1970.
    until: u64,
    /// Whether this machine can use the keys of tools that are in the copy.
    opens_tool_keys: bool,
    #[serde(skip)]
    directory: PathBuf,
    #[serde(skip)]
    is_alone: bool,
}

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let copy = Path::new(arguments.value("COPY"));
    let machine = Machine::open(Path::new(arguments.value("DIR")))?;
    machine.check_secrets()?;
    let _held = lock(&machine)?;
    put_redb_plainly();
    let Hash(key) = first_person(&machine)?;
    let own = machine.settings.machine;
    let count = u16::try_from(machine.settings.machines.len()).unwrap_or(u16::MAX);
    let members: BTreeSet<_> = (1..=count.max(1)).map(NodeId).collect();
    let data = machine.path(DATA);
    let explain = |error: Error| explain(&error, copy, &data);
    let first = (FIRST.into(), key);
    let kept = colossal_node::restore(copy, &data, (NodeId(own), &members), first);
    let kept = kept.map_err(explain)?;
    let until = kept.time().map_err(explain)?;
    let until = until.expect("the record that pauses everything has a time");
    // One that can't be read opens nothing.
    let opens_tool_keys = opens_tool_keys(&machine.path(CLUSTER_KEY), kept.rows()).unwrap_or(false);
    let restored = Restored {
        machine: own,
        copy: copy.to_owned(),
        // The one after it pauses everything.
        record: kept.last().0 - 1,
        until: until.0,
        opens_tool_keys,
        directory: machine.directory.clone(),
        is_alone: count == 0,
    };
    screen.show(&restored, ToString::to_string);
    Ok(())
}

fn explain(error: &Error, copy: &Path, data: &Path) -> Failure {
    let (copy, data) = (copy.display(), data.display());
    match error {
        Error::Blank => Failure::here(
            format!("nothing had happened yet when {copy} was made"),
            "Start the new machines as they are.",
        ),
        Error::NoBackup | Error::CutShort(_) => Failure::here(
            format!("{copy} can't be used: {error}"),
            "Bring the whole copy here again, or take another one. The machine is as it was.",
        ),
        Error::Occupied => Failure::here(
            format!("there is something in {data} already"),
            "This is only for a machine that never ran. `colossal init` makes new ones.",
        ),
        error => Failure::here(
            format!("{copy} can't be restored to {data}: {error}"),
            "Nothing is there now, and the copy is as it was. Run it again, or take another copy.",
        ),
    }
}

impl fmt::Display for Restored {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            machine,
            copy,
            record,
            until,
            ..
        } = self;
        writeln!(
            formatter,
            "Machine {machine} has what {} holds. The last thing in it happened {}, as record {record}.\n\
             Whatever came after that is gone.\n\nBefore you start it:\n",
            copy.display(),
            away(*until),
        )?;
        writeln!(
            formatter,
            "- The old machines have to stay off for good. They would do the same work once more."
        )?;
        if !self.is_alone {
            writeln!(
                formatter,
                "- Restore all machines of this cluster from the same copy. Each has to say record {record}."
            )?;
        }
        if !self.opens_tool_keys {
            let own = self.directory.join(CLUSTER_KEY);
            writeln!(
                formatter,
                "- {} doesn't open the keys of your tools. Put the one of the old cluster there.\n  \
                 If it is lost, set those keys again later.",
                own.display()
            )?;
        }
        write!(
            formatter,
            "\nThe cluster starts paused: no agent takes a step, and no call goes out. See what was open\n\
             when the copy was made:\n\n  colossal stuck\n\nNobody knows whether the calls there have \
             happened, and the agents may have made others after\nthe copy. So look at the tools \
             themselves, too. When you are done, let everything go on:\n\n  colossal resume\n\nThe first \
             key of the old cluster no longer works. The one that `colossal init` showed for this\n\
             cluster took its place. All other keys go on working."
        )
    }
}
