//! `colossal doctor DIR` finds out whether a computer is fit for a machine, and says what to do about
//! whatever isn't. It changes nothing.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, process};

use colossal_lock::{Sandbox, lock_down};
use rustix::process::{Resource, getrlimit};
use serde::Serialize;

use crate::arguments::Arguments;
use crate::failure::{Failure, Result};
use crate::screen::{Cell, Colour, Screen, bytes};
use crate::serve::computer::{Computer, Disk};
use crate::serve::parts::Parts;
use crate::serve::{blocked, find, lock};
use crate::settings::{DATA, Machine};

/// Tells this program to lock itself down as a worker does, and to try to read a file then.
pub(crate) const DRILL: &str = "doctor-drill";

/// So many writes of a page show how long a disk takes.
const WRITES: usize = 100;
/// A cluster saves in 1.4 to 1.9 ms on disks that take about 1. Each step and message waits for it.
const SLOW: Duration = Duration::from_millis(5);
/// A door lets in so many people at once, and the door has some files of its own.
const FILES: u64 = 20_064;
const CONNECT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Good,
    /// It works, but not as well as it could.
    Weak,
    /// The machine can't start, or not do its work.
    Bad,
}

#[derive(Debug, Serialize)]
struct Finding {
    about: &'static str,
    verdict: Verdict,
    found: String,
    /// What to do about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<String>,
}

pub(crate) fn run(arguments: &Arguments, screen: Screen) -> Result<()> {
    let machine = Machine::open(Path::new(arguments.value("DIR")))?;
    // Those of a machine that runs are its own.
    let is_running = lock(&machine).is_err();
    let mut findings = vec![
        secrets(&machine),
        parts(),
        computer(&machine),
        space(&machine),
        speed(&machine),
        workers(&machine),
        files(),
        ports(&machine, is_running),
    ];
    findings.extend(others(&machine));
    findings.extend(clock());
    findings.extend(swap());
    screen.show(&findings, |findings| describe(findings, screen));
    let bad = findings
        .iter()
        .filter(|it| it.verdict == Verdict::Bad)
        .count();
    if bad > 0 {
        let what = format!("this machine isn't fit: {bad} of these things are in the way");
        return Err(Failure::here(what, "Do what stands there, and look again."));
    }
    Ok(())
}

fn describe(findings: &[Finding], screen: Screen) -> String {
    let rows = findings.iter().map(|finding| {
        let verdict = match finding.verdict {
            Verdict::Good => Cell::new("good", Colour::Green),
            Verdict::Weak => Cell::new("weak", Colour::Yellow),
            Verdict::Bad => Cell::new("bad", Colour::Red),
        };
        let next = finding.next.as_deref().unwrap_or_default();
        let found = [&*finding.found, next].join(" ");
        [finding.about.into(), verdict, found.trim_end().into()]
    });
    screen.table(["WHAT", "", "FOUND"], &rows.collect::<Vec<_>>())
}

impl Finding {
    fn good(about: &'static str, found: impl Into<String>) -> Self {
        Self {
            about,
            verdict: Verdict::Good,
            found: found.into(),
            next: None,
        }
    }

    fn weak(about: &'static str, found: impl Into<String>, next: impl Into<String>) -> Self {
        Self {
            verdict: Verdict::Weak,
            next: Some(next.into()),
            ..Self::good(about, found)
        }
    }

    fn bad(about: &'static str, failure: &Failure) -> Self {
        let mut found = failure.what.clone();
        found[..1].make_ascii_uppercase();
        Self {
            about,
            verdict: Verdict::Bad,
            found: format!("{found}."),
            next: Some(failure.next.clone()),
        }
    }

    fn unknown(about: &'static str, error: &io::Error) -> Self {
        let failure = Failure::here(format!("this can't be found out: {error}"), "");
        Self::bad(about, &failure)
    }
}

fn secrets(machine: &Machine) -> Finding {
    match machine.check_secrets() {
        Ok(()) => Finding::good("secrets", "Nobody else on this computer may read them."),
        Err(failure) => Finding::bad("secrets", &failure),
    }
}

fn parts() -> Finding {
    match Parts::find() {
        Ok(_) => Finding::good("programs", "All parts of Colossal are there."),
        Err(failure) => Finding::bad("programs", &failure),
    }
}

fn computer(machine: &Machine) -> Finding {
    const ENOUGH: u64 = 2_000_000_000;
    let computer = match Computer::of(&machine.settings.computer) {
        Ok(computer) => computer,
        Err(error) => return Finding::unknown("computer", &error),
    };
    let found = format!(
        "{} processors and {} of memory for Colossal.",
        computer.processors,
        bytes(computer.memory)
    );
    if computer.memory < ENOUGH {
        let next = format!("Give it {} or more.", bytes(ENOUGH));
        Finding::weak("computer", found, next)
    } else {
        Finding::good("computer", found)
    }
}

fn space(machine: &Machine) -> Finding {
    let disk = match Disk::of(&machine.path(DATA)) {
        Ok(disk) => disk,
        Err(error) => return Finding::unknown("disk space", &error),
    };
    let found = format!("{} of {} are free.", bytes(disk.free), bytes(disk.total));
    let spare = disk.part(machine.settings.computer.spare);
    if disk.free >= spare {
        return Finding::good("disk space", found);
    }
    let what = format!(
        "only {} are free, and nothing new begins below {}",
        bytes(disk.free),
        bytes(spare)
    );
    Finding::bad("disk space", &Failure::here(what, "Make room."))
}

/// Writes as the log does: a page at a time, each waiting until it is on the disk.
fn speed(machine: &Machine) -> Finding {
    let path = machine.path(DATA).join("doctor");
    let measure = || {
        let mut file = File::create(&path)?;
        let mut times = Vec::with_capacity(WRITES);
        for _ in 0..WRITES {
            let start = Instant::now();
            file.write_all(&[7; 4096])?;
            file.sync_data()?;
            times.push(start.elapsed());
        }
        times.sort_unstable();
        Ok::<_, io::Error>(times)
    };
    let times = measure();
    let _ = fs::remove_file(&path);
    let times = match times {
        Ok(times) => times,
        Err(error) => return Finding::unknown("disk speed", &error),
    };
    let middle = times[WRITES / 2];
    let slowest = times[WRITES - 1];
    let found = format!("To save a page takes {middle:.1?}, and {slowest:.1?} at the longest.");
    if middle <= SLOW {
        return Finding::good("disk speed", found);
    }
    let next = "Every message and step waits for that. Put `data` on an SSD of this computer.";
    Finding::weak("disk speed", found, next)
}

/// Whether the system can hold back an agent that breaks out of the engine.
fn workers(machine: &Machine) -> Finding {
    let secret = machine.path(crate::settings::CLUSTER_KEY);
    let drill = || {
        let secret = fs::canonicalize(&secret)?;
        let mut drill = Command::new(env::current_exe()?);
        drill.arg(DRILL).arg(secret).output()
    };
    let output = match drill() {
        Ok(output) => output,
        Err(error) => return Finding::unknown("walls", &error),
    };
    if output.status.success() {
        return Finding::good("walls", "Agents' code can be locked in.");
    }
    let why = String::from_utf8_lossy(&output.stderr);
    let what = format!("agents' code can't be locked in: {}", why.trim_end());
    let next = "It takes Linux 6.2 or newer with Landlock, or macOS for development.";
    Finding::bad("walls", &Failure::here(what, next))
}

/// Ends well if the file can't be read any more.
pub(crate) fn drill(words: &[String]) {
    let [secret] = words else {
        return;
    };
    let why = match lock_down(Sandbox::Worker) {
        Ok(()) if File::open(secret).is_err() => return,
        Ok(()) => "files stay open to it".to_owned(),
        Err(error) => error.to_string(),
    };
    let _ = writeln!(io::stderr(), "{why}");
    process::exit(1);
}

fn files() -> Finding {
    match getrlimit(Resource::Nofile).maximum {
        Some(most) if most < FILES => Finding::weak(
            "open files",
            format!("A program may open {most}, so that many people at once are too many."),
            format!("Allow {FILES}, as with LimitNOFILE= in a unit of systemd."),
        ),
        _ => Finding::good("open files", "Programs may open enough."),
    }
}

fn ports(machine: &Machine, is_running: bool) -> Finding {
    if is_running {
        return Finding::good("ports", "This machine runs and has them.");
    }
    match blocked(&machine.settings) {
        Some(failure) => Finding::bad("ports", &failure),
        None => Finding::good("ports", "They are free."),
    }
}

/// Whether the other machines are there. They may not have been started yet.
fn others(machine: &Machine) -> Vec<Finding> {
    let settings = &machine.settings;
    let all = (1..).zip(&settings.machines);
    let others = all.filter(|(number, _)| *number != settings.machine);
    let reach = |(number, name): (u16, &String)| {
        let address = match find(number, name) {
            Ok(address) => address,
            Err(failure) => return Finding::bad("machines", &failure),
        };
        match TcpStream::connect_timeout(&address, CONNECT) {
            Ok(_) => Finding::good("machines", format!("Machine {number} listens at {name}.")),
            Err(error) => Finding::weak(
                "machines",
                format!("Machine {number} can't be reached at {name}: {error}."),
                "Start it, and let the firewalls between the machines through to that port.",
            ),
        }
    };
    others.map(reach).collect()
}

/// Whether something keeps the clock right. A Mac does so by itself.
fn clock() -> Option<Finding> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let mut ask = Command::new("timedatectl");
    let answer = ask
        .args(["show", "--property=NTPSynchronized", "--value"])
        .output();
    let is_right = answer.is_ok_and(|answer| answer.stdout.trim_ascii() == b"yes");
    Some(if is_right {
        Finding::good("clock", "It is kept right over the network.")
    } else {
        Finding::weak(
            "clock",
            "Nothing seems to keep it right.",
            "Timers are off by as much as the clock. Run chrony or systemd-timesyncd.",
        )
    })
}

/// What an agent keeps in memory shouldn't end up on a disk. A Mac encrypts it there.
fn swap() -> Option<Finding> {
    let swaps = fs::read_to_string("/proc/swaps").ok()?;
    // The first line has the names of the columns.
    Some(if swaps.lines().count() < 2 {
        Finding::good("swap", "There is none.")
    } else {
        Finding::weak(
            "swap",
            "What agents and gateways have in memory, keys too, may be written to the disk.",
            "Run `swapoff --all`, and take the swap out of /etc/fstab.",
        )
    })
}
