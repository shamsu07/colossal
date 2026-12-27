//! Room on the disk. What is left is measured now and then, on a thread that may wait for a disk.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::statvfs;
use rustix::io::retry_on_intr;

/// A machine that writes a gigabyte a second needs longer for a hundredth of its disk.
const EVERY: Duration = Duration::from_secs(5);

/// How much a disk holds, in bytes.
#[derive(Clone, Copy, Debug)]
pub(super) struct Disk {
    free: u64,
    total: u64,
}

/// Looks at the disk that this directory is on.
pub(super) struct Measure(PathBuf);

impl Measure {
    pub(super) fn run(self) -> io::Result<Disk> {
        let Self(directory) = self;
        let found = retry_on_intr(|| statvfs(&directory))?;
        Ok(Disk {
            free: found.f_bavail * found.f_frsize,
            total: found.f_blocks * found.f_frsize,
        })
    }
}

/// How many bytes history may take, which is what the log no longer needs: a third of the disk.
pub(super) fn for_history(directory: &Path) -> io::Result<u64> {
    Ok(Measure(directory.to_owned()).run()?.total / 3)
}

pub(super) struct Room {
    directory: PathBuf,
    /// So many hundredths of the disk are for what ends something.
    spare: u8,
    is_full: bool,
    /// None while it is being measured.
    next: Option<Instant>,
}

impl Room {
    pub(super) fn new(directory: PathBuf, spare: u8) -> Self {
        Self {
            directory,
            spare,
            is_full: false,
            next: Some(Instant::now()),
        }
    }

    pub(super) fn is_full(&self) -> bool {
        self.is_full
    }

    /// The next look at the disk, when it is time for it.
    pub(super) fn measure(&mut self, now: Instant) -> Option<Measure> {
        self.next.take_if(|next| *next <= now)?;
        Some(Measure(self.directory.clone()))
    }

    /// A disk is full until a little more than the spare part is free again, so that a machine
    /// doesn't go back and forth.
    pub(super) fn measured(&mut self, disk: Disk, now: Instant) {
        let spare = disk.total / 100 * u64::from(self.spare);
        let enough = if self.is_full {
            spare + spare / 10
        } else {
            spare
        };
        self.is_full = disk.free < enough;
        self.next = Some(now + EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_is_full_until_there_is_more_than_enough_room() {
        let mut room = Room::new(PathBuf::from("."), 10);
        let now = Instant::now();
        for (free, is_full) in [
            (100, false),
            (99, true),
            (109, true),
            (110, false),
            (100, false),
        ] {
            assert!(room.measure(now + EVERY).is_some());
            assert!(room.measure(now + EVERY).is_none(), "one look at a time");
            room.measured(Disk { free, total: 1_000 }, now);
            assert_eq!(room.is_full(), is_full, "{free} of 1000 bytes are free");
        }
        assert!(room.measure(now).is_none(), "it has just been measured");
    }

    #[test]
    fn a_disk_says_how_much_it_holds() {
        let disk = Measure(std::env::temp_dir()).run().unwrap();
        assert!((1 << 20..=disk.total).contains(&disk.free), "{disk:?}");
    }
}
