//! `colossal replay DIR [AGENT]` runs what agents did on a stopped machine again, and shows each step that
//! comes to something else now. `docs/keeping.md` says when that is of use.

use std::fmt;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use std::{env, process};

use colossal::server::{self, Difference, Replay, Unchecked, What, Wish, replay};
use colossal_core::RecordNumber;
use serde::Serialize;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::flag;

use crate::arguments::Arguments;
use crate::backup::hold;
use crate::failure::{Failure, Kind, Result};
use crate::screen::{Screen, indent, line};
use crate::serve;
use crate::settings::{DATA, FILE, Machine};

mod differences;

use differences::first_difference;

/// So many of the steps that differ are shown. If more do, they do for the same reason.
const MOST_SHOWN: usize = 100;

#[derive(Serialize)]
struct Report {
    records: u64,
    same: u64,
    different: u64,
    /// The first of them.
    shown: Vec<Shown>,
    unchecked: Vec<Reason>,
    /// The first record that the history lacks, if it has a hole.
    missing: Option<u64>,
    seconds: f64,
}

#[derive(Serialize)]
struct Shown {
    boundary: String,
    agent: String,
    turn: u64,
    step: u32,
    program: String,
    version: u64,
    record: u64,
    then: String,
    now: String,
}

#[derive(Serialize)]
struct Reason {
    steps: u64,
    code: &'static str,
    why: String,
}

/// A folder for what is only of use now.
struct Scratch(PathBuf);

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let directory = Path::new(arguments.value("DIR"));
    refuse_backup(directory)?;
    let machine = Machine::open(directory)?;
    let _held = hold(&machine)?;
    let data = machine.path(DATA);
    if !data.join("journal").exists() {
        return Err(Failure::here(
            "this machine has never run, so there is nothing to replay",
            "`colossal serve` starts it.",
        ));
    }
    let agent = arguments.get("AGENT");
    let stop = listen()?;
    let scratch = Scratch::new()?;
    let mut shown = Vec::new();
    let start = Instant::now();
    let found = replay(
        &data,
        &scratch.0,
        serve::workers(&machine)?,
        Wish { agent, stop: &stop },
        |difference| {
            if shown.len() < MOST_SHOWN {
                shown.push(Shown::from(difference));
            }
        },
    );
    let found = found.map_err(|error| {
        if stop.load(Ordering::Relaxed) {
            Failure::here(
                "stopped before the end, so it isn't known if all steps come to the same",
                "Nothing was changed. The next time it begins anew.",
            )
        } else {
            explain(&error, &data)
        }
    })?;
    if found.missing == Some(RecordNumber(1)) {
        return Err(Failure::here(
            "the beginning of this machine's history is gone, and nothing can be replayed without it",
            "The oldest history goes when the disk gets full. A machine that was filled by the others or \
             began with a backup never had it. Try the other machines of the cluster.",
        ));
    }
    let report = Report::new(&found, shown, start.elapsed().as_secs_f64());
    if let Some(agent) = agent
        && report.steps() == 0
    {
        return Err(Failure::new(
            Kind::Missing,
            format!("no agent called {} did anything here", line(agent)),
            "Without a name, the steps of all agents run again.",
        ));
    }
    screen.show(&report, ToString::to_string);
    report.conclude()
}

/// Becomes true when someone ends this, so that nothing of what it made stays behind.
fn listen() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        flag::register(signal, Arc::clone(&stop)).map_err(|error| {
            let what = format!("signals can't be heard: {error}");
            Failure::here(what, "Nothing was changed. Try again.")
        })?;
    }
    Ok(stop)
}

/// A backup has a machine's files, but not its settings.
fn refuse_backup(directory: &Path) -> Result<()> {
    if directory.join(FILE).exists() || !directory.join("journal").exists() {
        return Ok(());
    }
    Err(Failure::here(
        format!("{} is a backup, which has no history", directory.display()),
        "It says how things were when it was made, and not how they came to be. Replay the machine \
         itself.",
    ))
}

fn explain(error: &server::Error, data: &Path) -> Failure {
    Failure::here(
        format!("{} can't be replayed: {error}", data.display()),
        "Nothing was changed there. If the machine was killed or lost its power, start it once, stop it, \
         and try again.",
    )
}

impl Scratch {
    /// It holds all that agents and people said, so nobody else may look into it.
    fn new() -> Result<Self> {
        let folder = env::temp_dir().join(format!("colossal-replay-{}", process::id()));
        let unusable = |error| {
            let what = format!("{} can't be used: {error}", folder.display());
            Failure::here(
                what,
                "Set TMPDIR to a folder with room for all of the state.",
            )
        };
        DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .map_err(unusable)?;
        Ok(Self(folder))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // The system does it at some point if this can't.
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl From<Difference> for Shown {
    fn from(difference: Difference) -> Self {
        let Difference {
            record,
            at,
            program,
            version,
            what,
        } = difference;
        let (then, now) = match what {
            What::Result { then, now } => first_difference(&then, &now),
            What::Hash => (
                "It has one hash.".to_owned(),
                "It has another, though it asks for the same.".to_owned(),
            ),
            What::Nothing(trouble) => ("It had a result.".to_owned(), trouble),
        };
        Self {
            boundary: at.boundary.to_string(),
            agent: at.agent.0,
            turn: at.turn,
            step: at.step,
            program,
            version,
            record: record.0,
            then,
            now,
        }
    }
}

impl Report {
    fn new(found: &Replay, shown: Vec<Shown>, seconds: f64) -> Self {
        let unchecked = found.unchecked.iter().map(|(why, steps)| {
            let (code, why) = match why {
                Unchecked::Refused => (
                    "refused",
                    "nothing had come of them, because their agent was held, paused or further on when \
                     they were saved"
                        .to_owned(),
                ),
                Unchecked::Gone => ("gone", "their program is gone".to_owned()),
                Unchecked::Failed(trouble) => ("failed", trouble.clone()),
            };
            Reason {
                steps: *steps,
                code,
                why,
            }
        });
        Self {
            records: found.records,
            same: found.same,
            different: found.different,
            shown,
            unchecked: unchecked.collect(),
            missing: found.missing.map(|record| record.0),
            seconds,
        }
    }

    fn steps(&self) -> u64 {
        let unchecked = self.unchecked.iter().map(|reason| reason.steps);
        self.same + self.different + unchecked.sum::<u64>()
    }

    /// What a script has to know.
    fn conclude(&self) -> Result<()> {
        if self.different > 0 {
            return Err(Failure::here(
                format!("{} came to something else", steps(self.different)),
                "If another release of Colossal ran them, that can be why, so try it with that one. \
                 If not, it is a fault of ours, so please tell us.",
            ));
        }
        match self.missing {
            Some(record) => Err(Failure::here(
                format!("record {record} is missing, so nothing after it was looked at"),
                "This machine was away for so long that the others gave it their state. Try them.",
            )),
            None => Ok(()),
        }
    }
}

fn steps(count: u64) -> String {
    match count {
        1 => "1 step".to_owned(),
        count => format!("{count} steps"),
    }
}

impl fmt::Display for Report {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for shown in &self.shown {
            writeln!(formatter, "{shown}\n")?;
        }
        let more = self.different - u64::try_from(self.shown.len()).unwrap_or(self.different);
        if more > 0 {
            writeln!(formatter, "And {more} more.\n")?;
        }
        write!(
            formatter,
            "{} came to the same as before, in {} records.",
            steps(self.same),
            self.records
        )?;
        if self.different > 0 {
            write!(formatter, " {} didn't.", self.different)?;
        }
        for Reason {
            steps: count, why, ..
        } in &self.unchecked
        {
            let count = steps(*count);
            write!(
                formatter,
                "\nNot checked: {count}. The reason: {}.",
                line(why)
            )?;
        }
        Ok(())
    }
}

impl fmt::Display for Shown {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            boundary,
            agent,
            turn,
            step,
            program,
            version,
            record,
            then,
            now,
        } = self;
        let place = match &**boundary {
            "" => String::new(),
            boundary => format!(" in {}", line(boundary)),
        };
        let (agent, program) = (line(agent), line(program));
        writeln!(
            formatter,
            "{agent}{place}, turn {turn}, step {step}, with version {version} of {program} (record {record}):"
        )?;
        write!(
            formatter,
            "{}",
            indent(&format!("then: {}\nnow:  {}", line(then), line(now)))
        )
    }
}
