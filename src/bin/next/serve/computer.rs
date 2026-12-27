//! What a computer has, and how much of it Colossal takes for what.

use std::num::NonZero;
use std::path::Path;
use std::{io, thread};

use colossal_store::Memory;
use rustix::fs::statvfs;

use crate::settings::{Bytes, Share};

const MIB: u64 = 1 << 20;

/// What Colossal may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Computer {
    /// In bytes.
    pub(crate) memory: u64,
    pub(crate) processors: usize,
}

/// The room for a machine's files, in bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Disk {
    pub(crate) total: u64,
    /// The files that the machine has already may take up some of what it may use.
    pub(crate) free: u64,
    /// Below that, nothing new begins.
    pub(crate) spare: u64,
}

impl Computer {
    /// All that there is, or as much of it as the settings say.
    pub(crate) fn of(share: &Share) -> io::Result<Self> {
        let memory = match share.memory {
            Some(Bytes(memory)) => memory,
            None => memory()?,
        };
        let processors = match share.processors {
            Some(processors) => processors.max(1),
            None => thread::available_parallelism().map_or(1, NonZero::get),
        };
        Ok(Self { memory, processors })
    }

    /// For the state. With 256 MiB each, a million messages took 20 checkpoints, and four times that
    /// brought little more (`docs/measurements.md`).
    pub(crate) fn state(self) -> Memory {
        let part = (self.memory / 16).clamp(32 * MIB, 1024 * MIB);
        let part = usize::try_from(part).expect("a GiB fits into any address space of ours");
        Memory {
            changes: part,
            cache: part,
        }
    }

    /// For long answers in each gateway.
    pub(crate) fn answers(self) -> u64 {
        (self.memory / 32).max(64 * MIB)
    }

    /// The processors that run agents' steps. With more than two, one is for everything else.
    pub(crate) fn workers(self) -> usize {
        match self.processors {
            few @ ..=2 => few,
            many => many - 1,
        }
    }

    /// Workers that may stay for the next step of their boundary. An idle one takes about 1 MiB.
    pub(crate) fn processes(self) -> usize {
        let room = usize::try_from(self.memory / (64 * MIB)).unwrap_or(usize::MAX);
        room.clamp(self.workers() * 2, 1_000)
    }
}

impl Disk {
    /// The one that this directory is on, or as much of it as the settings say.
    pub(crate) fn of(directory: &Path, share: &Share) -> io::Result<Self> {
        let found = statvfs(directory)?;
        let most = share.disk.map_or(u64::MAX, |Bytes(most)| most);
        let total = most.min(found.f_blocks * found.f_frsize);
        Ok(Self {
            total,
            free: total.min(found.f_bavail * found.f_frsize),
            spare: total / 100 * u64::from(share.spare),
        })
    }

    /// For what programs begin with, which is made again if it isn't there.
    pub(crate) fn starts(self) -> u64 {
        (self.total / 50).min(10 * 1024 * MIB)
    }
}

/// The least of what the computer has and of what a container around this process allows.
#[cfg(target_os = "linux")]
fn memory() -> io::Result<u64> {
    use std::fs;

    let info = fs::read_to_string("/proc/meminfo")?;
    let total = info.lines().find_map(|line| {
        let total = line.strip_prefix("MemTotal:")?.trim().strip_suffix("kB")?;
        total.trim().parse::<u64>().ok()
    });
    let total = total.ok_or_else(|| io::Error::other("/proc/meminfo doesn't say MemTotal"))?;
    let group = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let group = group.lines().find_map(|line| line.strip_prefix("0::/"));
    let group = Path::new("/sys/fs/cgroup").join(group.unwrap_or_default());
    let limits = group.ancestors().filter_map(|group| {
        let limit = fs::read_to_string(group.join("memory.max")).ok()?;
        limit.trim().parse().ok()
    });
    Ok(limits.fold(total * 1024, u64::min))
}

#[cfg(not(target_os = "linux"))]
fn memory() -> io::Result<u64> {
    let mut ask = std::process::Command::new("/usr/sbin/sysctl");
    let answer = ask.args(["-n", "hw.memsize"]).output()?.stdout;
    let answer = String::from_utf8_lossy(&answer).trim().parse();
    answer.map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_computer_and_a_large_one_get_what_fits_them() {
        let computer = |gigabytes: u64, processors| Computer {
            memory: gigabytes << 30,
            processors,
        };
        for (computer, state, workers, processes) in [
            (computer(1, 1), 64, 1, 16),
            (computer(8, 2), 512, 2, 128),
            (computer(256, 64), 1024, 63, 1_000),
        ] {
            assert_eq!(computer.state().changes, state << 20);
            assert_eq!(
                (computer.workers(), computer.processes()),
                (workers, processes)
            );
        }
        assert_eq!(computer(1, 1).answers(), 64 << 20);
        assert_eq!(computer(8, 2).answers(), 256 << 20);
    }

    #[test]
    fn what_the_settings_say_goes() {
        let share = Share {
            memory: Some(Bytes(1_000)),
            processors: Some(3),
            ..Share::default()
        };
        let computer = Computer::of(&share).unwrap();
        assert_eq!((computer.memory, computer.processors), (1_000, 3));
        let all = Computer::of(&Share::default()).unwrap();
        assert!(all.memory > 1 << 28 && all.processors > 0, "{all:?}");
    }
}
