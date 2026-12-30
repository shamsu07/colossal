//! Room on the disk, which is measured now and then on a thread that may wait for the disk. When
//! little is left, the oldest history goes first. When that isn't enough, the machine is full.

use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use colossal_node::Unused;
use rustix::fs::statvfs;
use rustix::io::retry_on_intr;

/// What is written between two looks is room that a full machine lacks, so they are close together.
const EVERY: Duration = Duration::from_secs(1);

/// How much of the disk a machine may use.
#[derive(Clone, Copy, Debug)]
pub struct Space {
    /// So many bytes at most. None for all that the disk has.
    pub most: Option<u64>,
    /// So many hundredths of that stay free for settling, stopping and repair. Nothing new begins
    /// while too many machines have less than that.
    pub spare: u8,
}

/// How many bytes there are for the machine's files.
#[derive(Clone, Copy, Debug)]
pub(super) struct Disk {
    total: u64,
    free: u64,
    /// Those that the state's file has already, and doesn't use.
    unused: u64,
}

/// Looks at the disk that this directory is on.
pub(super) struct Measure {
    directory: PathBuf,
    most: Option<u64>,
    unused: Unused,
}

impl Measure {
    pub(super) fn run(self) -> io::Result<Disk> {
        let (total, free) = measure(&self.directory, self.most)?;
        let unused = self.unused.measure()?;
        Ok(Disk {
            total,
            free,
            unused,
        })
    }
}

/// How many bytes there are in all, and how many are left.
fn measure(directory: &Path, most: Option<u64>) -> io::Result<(u64, u64)> {
    let disk = retry_on_intr(|| statvfs(directory))?;
    let total = disk.f_blocks * disk.f_frsize;
    let free = disk.f_bavail * disk.f_frsize;
    Ok(match most {
        None => (total, free),
        Some(most) => {
            let left = most.saturating_sub(taken(directory)?);
            (most.min(total), left.min(free))
        }
    })
}

/// How many bytes of the disk a file takes up, or all in a directory.
fn taken(path: &Path) -> io::Result<u64> {
    let look = || {
        let meta = path.symlink_metadata()?;
        if !meta.is_dir() {
            return Ok(meta.blocks() * 512);
        }
        let mut sum = 0;
        for file in path.read_dir()? {
            sum += taken(&file?.path())?;
        }
        Ok(sum)
    };
    look().or_else(|error: io::Error| match error.kind() {
        // It may be deleted at any moment.
        io::ErrorKind::NotFound => Ok(0),
        _ => Err(error),
    })
}

pub(super) struct Room {
    directory: PathBuf,
    space: Space,
    is_full: bool,
    /// None while it is being measured.
    next: Option<Instant>,
}

impl Room {
    pub(super) fn new(directory: PathBuf, space: Space) -> Self {
        Self {
            directory,
            space,
            is_full: false,
            next: Some(Instant::now()),
        }
    }

    /// How many bytes history may take: a third of all.
    pub(super) fn for_history(&self) -> io::Result<u64> {
        Ok(measure(&self.directory, self.space.most)?.0 / 3)
    }

    pub(super) fn is_full(&self) -> bool {
        self.is_full
    }

    /// The next look at the disk, when it is time for it.
    pub(super) fn measure(&mut self, unused: Unused, now: Instant) -> Option<Measure> {
        self.next.take_if(|next| *next <= now)?;
        Some(Measure {
            directory: self.directory.clone(),
            most: self.space.most,
            unused,
        })
    }

    /// Returns how many bytes of history should go, which is some before the machine is full.
    pub(super) fn measured(&mut self, disk: Disk, now: Instant) -> u64 {
        self.next = Some(now + EVERY);
        let spare = disk.total / 100 * u64::from(self.space.spare);
        // A little more than that has to be free again, so that a machine doesn't go back and forth.
        let enough = if self.is_full {
            spare + spare / 10
        } else {
            spare
        };
        // What is unused in the state's file is only estimated, and the log can't use it. But that file
        // never gets shorter, so a machine whose disk has less than this stays full for good.
        self.is_full = disk.free + disk.unused < enough || disk.free < enough / 4;
        (spare + spare / 2).saturating_sub(disk.free)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn room() -> Room {
        let space = Space {
            most: None,
            spare: 10,
        };
        Room::new(PathBuf::from("."), space)
    }

    /// Whether a disk with 1000 bytes is full then, and how much history has to go.
    fn measured(room: &mut Room, free: u64, unused: u64) -> (bool, u64) {
        let total = 1_000;
        let disk = Disk {
            total,
            free,
            unused,
        };
        let surplus = room.measured(disk, Instant::now());
        (room.is_full(), surplus)
    }

    #[test]
    fn a_disk_is_full_until_there_is_more_than_enough_room() {
        let mut room = room();
        let frees = [100, 99, 109, 110, 100];
        let full = frees.map(|free| measured(&mut room, free, 0).0);
        assert_eq!(full, [false, true, true, false, false]);
    }

    #[test]
    fn history_goes_before_a_disk_is_full() {
        let mut room = room();
        assert_eq!(measured(&mut room, 150, 0), (false, 0));
        assert_eq!(measured(&mut room, 149, 0), (false, 1));
        assert_eq!(measured(&mut room, 100, 0), (false, 50));
        assert_eq!(measured(&mut room, 0, 0), (true, 150));
    }

    #[test]
    fn room_in_the_file_of_the_state_is_as_good_until_little_else_is_left() {
        let mut room = room();
        assert_eq!(measured(&mut room, 60, 39), (true, 90));
        assert_eq!(measured(&mut room, 60, 50), (false, 90));
        assert_eq!(measured(&mut room, 25, 900), (false, 125));
        assert_eq!(measured(&mut room, 24, 900), (true, 126));
        assert_eq!(measured(&mut room, 26, 900), (true, 124));
        assert_eq!(measured(&mut room, 27, 900), (false, 123));
    }

    #[test]
    fn a_machine_counts_its_own_files_if_it_may_not_use_the_whole_disk() {
        let directory = tempfile::tempdir().unwrap();
        let inside = directory.path().join("inside");
        fs::create_dir(&inside).unwrap();
        fs::write(directory.path().join("one"), vec![1; 100_000]).unwrap();
        fs::write(inside.join("other"), vec![1; 200_000]).unwrap();
        let (total, free) = measure(directory.path(), Some(1_000_000)).unwrap();
        assert_eq!(total, 1_000_000);
        assert!((650_000..=700_000).contains(&free), "{free}");
        assert_eq!(measure(directory.path(), Some(1)).unwrap(), (1, 0));
        fs::remove_dir_all(&inside).unwrap();
        assert_eq!(taken(&inside).unwrap(), 0, "it went just now");
        let (total, free) = measure(directory.path(), None).unwrap();
        assert!((1 << 20..=total).contains(&free), "{free} of {total}");
    }
}
