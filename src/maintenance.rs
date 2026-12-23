//! Offline maintenance for a stopped node. Hold the same lock as the writer, and
//! publish a new directory only after checking the entire copy. Never repair the source.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use rustix::fs::{CWD, RenameFlags, renameat_with};
use sha2::{Digest, Sha256};

use crate::journal::Inspection;
use crate::journal::archive::{directory, segments};
use crate::node::MAX_DEPTH;
use crate::{Error, Result, record, store};

const FORMAT: &[u8; 8] = b"COLBAK\0\x01";
const MANIFEST: &str = "backup.sha256";

/// Copies all logs, archives and checkpoints of a stopped node to a new directory.
/// Treat the backup as sensitive. Its checksum detects damage, not malicious edits.
///
/// Returns the first entry of each partition's history, in order of partition. It is past 1 where
/// the node deleted its oldest history, which recovery doesn't need and [`replay`](crate::replay)
/// does.
pub fn backup(dir: &Path, copy: &Path) -> Result<Vec<u64>> {
    publish(dir, copy, |stage| {
        let files = Files::open(dir, false)?;
        let digest = files.transfer(dir, false, Some(stage))?;
        let staged = Files::open(stage, true)?;
        if staged.transfer(stage, true, None)? != digest {
            return Err(Error::Corrupt("backup: disk copy differs".into()));
        }
        staged.verify_stores(stage)?;
        let mut file = File::create_new(stage.join(MANIFEST))?;
        file.write_all(FORMAT)?;
        file.write_all(&digest)?;
        file.sync_all()?;
        Ok(files.starts)
    })
}

/// Checks a complete backup and restores its original identity to a fresh directory.
/// Fence the original process and any newer cluster before starting the result.
pub fn restore(copy: &Path, dir: &Path) -> Result<()> {
    publish(copy, dir, |stage| {
        let mut manifest = File::open(regular(copy.join(MANIFEST))?)?;
        let mut format = [0; 8];
        let mut expected = [0; 32];
        manifest.read_exact(&mut format)?;
        manifest.read_exact(&mut expected)?;
        if &format != FORMAT || manifest.metadata()?.len() != 40 {
            return Err(Error::Unsupported("other backup formats"));
        }
        let files = Files::open(copy, true)?;
        if files.transfer(copy, true, Some(stage))? != expected {
            return Err(Error::Corrupt("backup: checksum mismatch".into()));
        }
        let staged = Files::open(stage, false)?;
        if staged.transfer(stage, false, None)? != expected {
            return Err(Error::Corrupt("backup: disk copy differs".into()));
        }
        staged.verify_stores(stage)
    })
}

fn publish<T>(from: &Path, to: &Path, build: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    let parent = to
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if parent.canonicalize()?.starts_with(from.canonicalize()?) {
        return Err(Error::Refused("destination inside source".into()));
    }
    if to.try_exists()? {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
    }
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(io::Error::other)?;
    let stage = parent.join(format!(".colossal-{:032x}", u128::from_le_bytes(nonce)));
    fs::DirBuilder::new().mode(0o700).create(&stage)?;
    let result = build(&stage).and_then(|built| {
        File::open(&stage)?.sync_all()?;
        renameat_with(CWD, &stage, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from)?;
        Ok(built)
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
        return result;
    }
    File::open(parent)?.sync_all()?;
    result
}

fn regular(path: PathBuf) -> Result<PathBuf> {
    if !path.symlink_metadata()?.is_file() {
        return Err(Error::Corrupt("expected regular storage file".into()));
    }
    Ok(path)
}

/// Relative file names are derived from the checked layout, never supplied by the manifest.
struct Files {
    journal: Inspection,
    paths: Vec<PathBuf>,
    /// The first entry of each partition's history.
    starts: Vec<u64>,
}

fn wal(backup: bool) -> &'static str {
    if backup { "journal.backup" } else { "journal" }
}

fn decode(data: &[u8]) -> Result<()> {
    record::decode(data).map(drop)
}

impl Files {
    fn open(dir: &Path, backup: bool) -> Result<Self> {
        let journal = Inspection::open(&regular(dir.join(wal(backup)))?, MAX_DEPTH, decode)?;
        let mut paths = vec![PathBuf::from("journal")];
        let mut starts = Vec::new();
        let archive = Path::new("journal.archive");
        directory(&dir.join(archive))?;
        for group in 0..journal.partitions {
            let store = PathBuf::from(format!("partition-{group}.store"));
            store::require_settled(&dir.join(&store), journal.id, group)?;
            regular(dir.join(&store))?;
            paths.push(store);
            let prefix = archive.join(group.to_string());
            let files = segments(&dir.join(&prefix))?;
            starts.push(journal.check_archive(group, &files, decode)?);
            for start in files.keys() {
                paths.push(prefix.join(format!("{start:020}")));
            }
        }
        Ok(Self {
            journal,
            paths,
            starts,
        })
    }

    // Check the exact bytes about to be published. Only the private staging
    // directory may contain scratch space for a crashed store's recovery.
    fn verify_stores(&self, stage: &Path) -> Result<()> {
        for group in 0..self.journal.partitions {
            let path = stage.join(format!("partition-{group}.store"));
            let range = self.journal.store_range(group);
            let index = self.journal.stored(group);
            let snapshot = store::verify_staged(&path, self.journal.id, group, range, index)?;
            decode(&snapshot.unwrap_or_default())?;
        }
        Ok(())
    }

    fn transfer(&self, from: &Path, backup: bool, to: Option<&Path>) -> Result<[u8; 32]> {
        let mut hash = Sha256::new();
        hash.update(FORMAT);
        let mut buffer = vec![0; 64 << 10];
        for path in &self.paths {
            let name = path.as_os_str().as_encoded_bytes();
            hash.update((name.len() as u64).to_le_bytes());
            hash.update(name);
            let file = |dir: &Path, backup| {
                if path == Path::new("journal") {
                    dir.join(wal(backup))
                } else {
                    dir.join(path)
                }
            };
            let mut source = File::open(file(from, backup))?;
            let mut target = if let Some(dir) = to {
                let target = file(dir, !backup);
                fs::create_dir_all(target.parent().expect("a path inside staging"))?;
                Some(File::create_new(target)?)
            } else {
                None
            };
            let mut remaining = source.metadata()?.len();
            hash.update(remaining.to_le_bytes());
            while remaining > 0 {
                let n =
                    usize::try_from(remaining.min(buffer.len() as u64)).expect("a buffer length");
                source.read_exact(&mut buffer[..n])?;
                hash.update(&buffer[..n]);
                if let Some(out) = &mut target {
                    out.write_all(&buffer[..n])?;
                }
                remaining -= n as u64;
            }
            if let (Some(out), Some(dir)) = (target, to) {
                out.sync_all()?;
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    File::open(dir.join(parent))?.sync_all()?;
                }
            }
        }
        if let Some(dir) = to {
            let archive = dir.join("journal.archive");
            if archive.exists() {
                File::open(archive)?.sync_all()?;
            }
        }
        Ok(hash.finalize().into())
    }
}
