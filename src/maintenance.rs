//! Offline maintenance for a stopped node. Hold the same lock as the writer, and
//! publish a new directory only after checking the entire copy. Never repair the source.
//!
//! A legacy single-voter import needs its complete log, a snapshot proving membership,
//! the original templates and matching outcomes. The old writer took no lock. Keep it stopped.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use rustix::fs::{CWD, RenameFlags, renameat_with};
use sha2::{Digest, Sha256};

use crate::agent::Status;
use crate::journal::{self, Inspection};
use crate::node::MAX_DEPTH;
use crate::record::{self, AgentRecord, Batch, Record};
use crate::{
    AgentId, Cluster, Error, Node, Partition, Result, Template, TenantId, Workers, replay, store,
};

const FORMAT: &[u8; 8] = b"COLBAK\0\x01";
const MANIFEST: &str = "backup.sha256";

/// Copies all logs, archives and checkpoints of a stopped node to a new directory.
/// Treat the backup as sensitive. Its checksum detects damage, not malicious edits.
pub fn backup(dir: &Path, copy: &Path) -> Result<()> {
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
        Ok(())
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

fn publish(from: &Path, to: &Path, build: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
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
    let result = build(&stage).and_then(|()| {
        File::open(&stage)?.sync_all()?;
        renameat_with(CWD, &stage, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from)?;
        Ok(())
    });
    if let Err(err) = result {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }
    Ok(File::open(parent)?.sync_all()?)
}

fn regular(path: PathBuf) -> Result<PathBuf> {
    if !path.symlink_metadata()?.is_file() {
        return Err(Error::Corrupt("expected regular storage file".into()));
    }
    Ok(path)
}

fn directory(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(Error::Corrupt("expected archive directory".into())),
    }
}

fn segments(dir: &Path) -> Result<BTreeMap<u64, PathBuf>> {
    let mut segments = BTreeMap::new();
    if directory(dir)? {
        for file in fs::read_dir(dir)? {
            let file = file?;
            let name = file.file_name();
            let first = name.to_str().and_then(|s| s.parse::<u64>().ok());
            let Some(first) = first.filter(|&n| n != 0 && name == format!("{n:020}").as_str())
            else {
                return Err(Error::Corrupt("archive: invalid segment name".into()));
            };
            segments.insert(first, regular(file.path())?);
        }
    }
    Ok(segments)
}

/// Relative file names are derived from the checked layout, never supplied by the manifest.
struct Files {
    journal: Inspection,
    paths: Vec<PathBuf>,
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
        let archive = Path::new("journal.archive");
        directory(&dir.join(archive))?;
        for group in 0..journal.partitions {
            let store = PathBuf::from(format!("partition-{group}.store"));
            store::require_settled(&dir.join(&store), journal.id, group)?;
            regular(dir.join(&store))?;
            paths.push(store);
            let prefix = archive.join(group.to_string());
            let files = segments(&dir.join(&prefix))?;
            journal.check_archive(group, &files, decode)?;
            for start in files.keys() {
                paths.push(prefix.join(format!("{start:020}")));
            }
        }
        Ok(Self { journal, paths })
    }

    // Check the exact bytes about to be published. Only the private staging
    // directory may contain scratch space for a crashed store's recovery.
    fn verify_stores(&self, stage: &Path) -> Result<()> {
        for group in 0..self.journal.partitions {
            let path = stage.join(format!("partition-{group}.store"));
            let (min, max, _) = self.journal.bounds(group);
            store::verify_staged(&path, self.journal.id, group, min, max)?;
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

/// Converts a stopped pre-shared-WAL node with one proven voter and compacted,
/// contiguous histories. Supply the original tenants and code. The import never
/// calls providers and refuses pending calls or inter-partition traffic.
pub fn migrate_single(
    from: &Path,
    to: &Path,
    node: u64,
    depth: u8,
    agents: &[(AgentId, TenantId, Template)],
    workers: &mut Workers,
) -> Result<()> {
    if depth > MAX_DEPTH || node == 0 || agents.is_empty() || from.join("journal").try_exists()? {
        return Err(Error::Refused(
            "expected legacy node, voter, depth and original agents".into(),
        ));
    }
    let mut bindings = BTreeMap::new();
    for (id, tenant, template) in agents {
        if bindings
            .insert(*id, (*tenant, template.revision()))
            .is_some()
        {
            return Err(Error::AgentExists(*id));
        }
    }
    publish(from, to, |stage| {
        let path = stage.join("journal");
        let (mut journal, _) = journal::Journal::open_node(&path, node, depth, &[node])?;
        let mut expected = BTreeSet::new();
        for partition in Partition::all(depth) {
            let name = format!("partition-{}", partition.prefix);
            let old = regular(from.join(&name))?;
            for suffix in ["", ".state", ".store", ".archive"] {
                expected.insert(format!("{name}{suffix}"));
            }
            regular(old.with_extension("state"))?;
            regular(old.with_extension("store"))?;
            let archive = segments(&old.with_extension("archive"))?;
            let (mut entries, state) = journal::legacy_single(&old, node, &archive)?;
            bind(&mut entries, partition, &bindings)?;
            journal.write(
                partition.prefix,
                vec![
                    journal::Write::Entries(entries),
                    journal::Write::State(state),
                ],
            )?;
        }
        for entry in fs::read_dir(from)? {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("partition-") && !expected.contains(name.as_ref()) {
                return Err(Error::Refused("unexpected legacy partition files".into()));
            }
        }
        journal.sync()?;
        drop(journal);
        for partition in Partition::all(depth) {
            let report = replay(&path, partition, agents, workers)?;
            if let Some(divergence) = report.diverged.first() {
                return Err(Error::Diverged(divergence.agent));
            }
            if report.gap.is_some() || report.steps == 0 {
                return Err(Error::Corrupt(
                    "legacy history: incomplete or no steps".into(),
                ));
            }
        }
        rebuild(stage, node, depth, agents)?;
        for partition in Partition::all(depth) {
            let history = journal::history(&path, depth, partition.prefix, |_| Ok(()))?;
            if history.gap.is_some() || history.last != history.committed {
                return Err(Error::Corrupt("import: unconfirmed journal tail".into()));
            }
            let name = format!("partition-{}.store", partition.prefix);
            if !store::same_state(&from.join(&name), &stage.join(&name))? {
                return Err(Error::Corrupt(format!(
                    "{name}: state differs after replay"
                )));
            }
        }
        Files::open(stage, false)?.verify_stores(stage)?;
        Ok(())
    })
}

fn bind(
    entries: &mut [raft::eraftpb::Entry],
    partition: Partition,
    bindings: &BTreeMap<AgentId, (TenantId, [u8; 32])>,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut waiting = BTreeSet::new();
    for entry in entries {
        let mut batch = Batch::default();
        for record in record::decode(&entry.data)? {
            let id = match record {
                Record::Input { agent, .. } | Record::Agent(agent, AgentRecord::Event(_)) => agent,
                Record::Agent(agent, AgentRecord::Step(step)) => {
                    if step.status == Status::Waiting {
                        waiting.insert(agent);
                    } else {
                        waiting.remove(&agent);
                    }
                    agent
                }
                Record::Agent(agent, AgentRecord::Grant { target, tenant, .. }) => {
                    if bindings.get(&target).is_none_or(|b| b.0 != tenant) {
                        return Err(Error::Revision(target));
                    }
                    agent
                }
                Record::Sent { .. }
                | Record::Received { .. }
                | Record::Refused { .. }
                | Record::Acked { .. } => {
                    return Err(Error::Unsupported("legacy cross-partition histories"));
                }
                Record::Agent(
                    _,
                    AgentRecord::State(_)
                    | AgentRecord::Response(_)
                    | AgentRecord::Uncertain
                    | AgentRecord::Rejected(_),
                )
                | Record::Request { .. }
                | Record::Binding(..)
                | Record::Channel(_) => {
                    return Err(Error::Corrupt("legacy journal: unexpected record".into()));
                }
            };
            if !partition.holds(id) {
                return Err(Error::WrongPartition);
            }
            if seen.insert(id) {
                let &(tenant, revision) = bindings.get(&id).ok_or(Error::NoAgent(id))?;
                batch.append_binding(id, tenant, revision);
            }
        }
        if !batch.is_empty() {
            let mut data = batch.into_bytes();
            data.append(&mut entry.data);
            entry.data = data;
        }
    }
    if !waiting.is_empty() {
        return Err(Error::Unsupported("legacy calls with unknown outcome"));
    }
    Ok(())
}

/// Commit any tail by electing the sole voter, without manufacturing a new commit index.
fn rebuild(
    stage: &Path,
    id: u64,
    depth: u8,
    agents: &[(AgentId, TenantId, Template)],
) -> Result<()> {
    let cluster = Cluster {
        depth,
        nodes: BTreeMap::from([(id, ([127, 0, 0, 1], 0).into())]),
    };
    let mut node = Node::open(stage, id, cluster)?;
    for (agent, tenant, template) in agents {
        node.add(*agent, *tenant, template)?;
    }
    for _ in 0..40 {
        node.tick()?;
        if !node.propose()?.is_empty() {
            return Err(Error::Unsupported("legacy calls with unknown outcome"));
        }
        if Partition::all(depth).all(|p| node.serves(p).is_some()) {
            return node.finish_import();
        }
    }
    Err(Error::NotServing)
}
