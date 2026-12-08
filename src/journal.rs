//! The journal: a node's Raft log and hard state, on disk.
//!
//! The log is one append-only file of Raft entries. An entry's data is a batch of records, each an
//! event queued for an agent or a step an agent ran, tagged with the agent's id. An entry is
//! written as one frame: a CRC-32 checksum, a length, and the entry in protobuf; the checksum covers
//! the length and the entry. [`Journal::append`] returns once its entries are durable. So a crash
//! can only damage the last frame, which was never acknowledged. A process crash leaves part of it;
//! a machine crash can leave garbage. Opening the journal drops everything from the first frame
//! that is incomplete or fails its checksum, which makes every entry all or nothing.
//!
//! The hard state (term, vote and commit index) lives in a small file next to the log, replaced
//! whole when the term or vote changes.
//!
//! After a write fails, the files may not match memory: the journal must not be used again until
//! it is reopened.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use prost::Message as _;
use raft::eraftpb::{Entry, HardState};
use wasmtime::{Result, bail};

use crate::agent::{Output, Status, Step};

/// A node's Raft log and hard state.
pub struct Journal {
    file: File,
    state_path: PathBuf,
    /// Where each entry's frame ends in the file: the entry at index `i` ends at `ends[i - 1]`.
    ends: Vec<u64>,
    /// The term and vote last written to disk.
    saved: (u64, u64),
}

/// A journaled record of one agent.
#[derive(Debug, PartialEq, Eq)]
pub enum Record {
    /// An event queued for the agent.
    Event(Vec<u8>),
    /// A step the agent ran.
    Step(Step),
}

/// Records collected for one entry, each with its length in front.
#[derive(Default)]
pub struct Batch(Vec<u8>);

impl Journal {
    /// Opens the journal at `path`, creating it if needed, and returns it with the entries and the
    /// hard state it holds.
    pub fn open(path: &Path) -> Result<(Self, Vec<Entry>, HardState)> {
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(path)?;
        // A new file survives a machine crash only once its directory entry is on disk too.
        sync_dir(path)?;

        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let mut entries = Vec::new();
        let mut ends = Vec::new();
        let mut rest = bytes.as_slice();
        while let Some(frame) = next_frame(&mut rest) {
            let entry = Entry::decode(frame)?;
            if entry.index != entries.len() as u64 + 1 {
                bail!("corrupt journal: entry {} out of place", entry.index);
            }
            entries.push(entry);
            ends.push(u64::try_from(bytes.len() - rest.len())?);
        }
        file.set_len(ends.last().copied().unwrap_or(0))?;

        let state_path = path.with_extension("state");
        let state = match fs::read(&state_path) {
            Ok(bytes) => HardState::decode(bytes.as_slice())?,
            Err(err) if err.kind() == ErrorKind::NotFound => HardState::default(),
            Err(err) => return Err(err.into()),
        };
        let journal = Self {
            file,
            state_path,
            ends,
            saved: (state.term, state.vote),
        };
        Ok((journal, entries, state))
    }

    /// Appends `entries` and returns once they are on disk. They replace any entries already at
    /// their indexes and after: a new leader overwrites entries that were never committed.
    pub fn append(&mut self, entries: &[Entry]) -> Result<()> {
        let Some(first) = entries.first() else {
            return Ok(());
        };
        let kept = usize::try_from(first.index - 1)?;
        if kept > self.ends.len() {
            bail!("journal: entry {} would leave a gap", first.index);
        }
        self.ends.truncate(kept);
        let start = self.ends.last().copied().unwrap_or(0);
        self.file.set_len(start)?;

        let mut frames = Vec::new();
        let mut ends = Vec::new();
        for entry in entries {
            push_frame(&mut frames, &entry.encode_to_vec());
            ends.push(start + frames.len() as u64);
        }
        self.file.write_all(&frames)?;
        self.file.sync_data()?;
        self.ends.extend(ends);
        Ok(())
    }

    /// Saves `state` if its term or vote changed. The commit index alone need not be durable: a
    /// restarted node learns it again from the leader. Skipping it keeps a disk sync off every
    /// commit.
    pub fn save_state(&mut self, state: &HardState) -> Result<()> {
        if (state.term, state.vote) == self.saved {
            return Ok(());
        }
        // The file is replaced whole, so a crash leaves either the old state or the new one.
        let new = self.state_path.with_extension("state-new");
        let mut file = File::create(&new)?;
        file.write_all(&state.encode_to_vec())?;
        file.sync_all()?;
        fs::rename(&new, &self.state_path)?;
        sync_dir(&self.state_path)?;
        self.saved = (state.term, state.vote);
        Ok(())
    }
}

impl Batch {
    /// Adds an event queued for `agent`.
    pub fn append_event(&mut self, agent: u64, event: &[u8]) {
        let mut record = agent.to_le_bytes().to_vec();
        record.push(0);
        put_bytes(&mut record, event);
        put_bytes(&mut self.0, &record);
    }

    /// Adds a step `agent` ran.
    pub fn append_step(&mut self, agent: u64, step: &Step) {
        let mut record = agent.to_le_bytes().to_vec();
        record.push(1);
        encode_step(&mut record, step);
        put_bytes(&mut self.0, &record);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

/// Decodes the records of an entry, each with the id of its agent.
pub fn records(mut bytes: &[u8]) -> Result<Vec<(u64, Record)>> {
    let mut records = Vec::new();
    while !bytes.is_empty() {
        records.push(decode(take_bytes(&mut bytes)?)?);
    }
    Ok(records)
}

/// Flushes the directory entry of the file at `path`.
fn sync_dir(path: &Path) -> Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    File::open(dir.unwrap_or(Path::new(".")))?.sync_all()?;
    Ok(())
}

fn push_frame(out: &mut Vec<u8>, body: &[u8]) {
    let len = (body.len() as u64).to_le_bytes();
    out.extend(checksum(&len, body).to_le_bytes());
    out.extend(len);
    out.extend(body);
}

/// Splits the next intact frame off `rest` and returns its body, or returns `None` at the end of
/// the log or at a damaged frame.
fn next_frame<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (crc, after_crc) = rest.split_first_chunk::<4>()?;
    let (len, after_len) = after_crc.split_first_chunk::<8>()?;
    let body = after_len.get(..usize::try_from(u64::from_le_bytes(*len)).ok()?)?;
    if checksum(len, body) != u32::from_le_bytes(*crc) {
        return None;
    }
    *rest = &after_len[body.len()..];
    Some(body)
}

fn checksum(len: &[u8; 8], body: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(len);
    hasher.update(body);
    hasher.finalize()
}

fn encode_step(out: &mut Vec<u8>, step: &Step) {
    match &step.result {
        None => out.push(0),
        Some(result) => {
            out.push(1);
            put_bytes(out, result);
        }
    }
    out.extend(step.time.to_le_bytes());
    out.extend(step.seed);
    out.push(match step.status {
        Status::Waiting => 0,
        Status::Done => 1,
        Status::Failed => 2,
    });
    for output in &step.outputs {
        match output {
            Output::Put { key, value } => {
                out.push(0);
                put_bytes(out, key.as_bytes());
                put_bytes(out, value.as_bytes());
            }
            Output::Call(request) => {
                out.push(1);
                put_bytes(out, request);
            }
            Output::Send { to, message } => {
                out.push(2);
                out.extend(to.to_le_bytes());
                put_bytes(out, message);
            }
        }
    }
}

fn decode(mut body: &[u8]) -> Result<(u64, Record)> {
    let agent = u64::from_le_bytes(take(&mut body, 8)?.try_into()?);
    let record = match take(&mut body, 1)? {
        [0] => Record::Event(take_bytes(&mut body)?.to_vec()),
        [1] => Record::Step(decode_step(body)?),
        _ => bail!("corrupt journal: unknown record kind"),
    };
    Ok((agent, record))
}

fn decode_step(mut body: &[u8]) -> Result<Step> {
    let result = match take(&mut body, 1)? {
        [0] => None,
        [1] => Some(take_bytes(&mut body)?.to_vec()),
        _ => bail!("corrupt journal: unknown step input"),
    };
    let time = i64::from_le_bytes(take(&mut body, 8)?.try_into()?);
    let seed = take(&mut body, 32)?.try_into()?;
    let status = match take(&mut body, 1)? {
        [0] => Status::Waiting,
        [1] => Status::Done,
        [2] => Status::Failed,
        _ => bail!("corrupt journal: unknown step status"),
    };
    let mut outputs = Vec::new();
    while !body.is_empty() {
        outputs.push(match take(&mut body, 1)? {
            [0] => Output::Put {
                key: String::from_utf8(take_bytes(&mut body)?.to_vec())?,
                value: String::from_utf8(take_bytes(&mut body)?.to_vec())?,
            },
            [1] => Output::Call(take_bytes(&mut body)?.to_vec()),
            [2] => Output::Send {
                to: u64::from_le_bytes(take(&mut body, 8)?.try_into()?),
                message: take_bytes(&mut body)?.to_vec(),
            },
            _ => bail!("corrupt journal: unknown output kind"),
        });
    }
    Ok(Step {
        result,
        time,
        seed,
        status,
        outputs,
    })
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u64).to_le_bytes());
    out.extend(bytes);
}

fn take<'a>(body: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    if body.len() < len {
        bail!("corrupt journal: truncated field");
    }
    let (head, tail) = body.split_at(len);
    *body = tail;
    Ok(head)
}

fn take_bytes<'a>(body: &mut &'a [u8]) -> Result<&'a [u8]> {
    let len = u64::from_le_bytes(take(body, 8)?.try_into()?);
    take(body, usize::try_from(len)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<(u64, Record)> {
        let waiting = Step {
            result: None,
            time: 1_700_000_000_000_000_000,
            seed: [7; 32],
            status: Status::Waiting,
            outputs: vec![Output::Call(b"amount".to_vec())],
        };
        let done = Step {
            result: Some(b"1".to_vec()),
            time: 1_700_000_000_500_000_000,
            seed: [9; 32],
            status: Status::Done,
            outputs: vec![
                Output::Put {
                    key: "count".into(),
                    value: "1".into(),
                },
                Output::Send {
                    to: 1,
                    message: b"counted".to_vec(),
                },
            ],
        };
        vec![
            (1, Record::Event(b"increment".to_vec())),
            (1, Record::Step(waiting)),
            (2, Record::Step(done)),
        ]
    }

    /// The sample records as the entry at `index`, of `term`.
    fn entry(index: u64, term: u64) -> Entry {
        let mut batch = Batch::default();
        for (agent, record) in sample() {
            match record {
                Record::Event(event) => batch.append_event(agent, &event),
                Record::Step(step) => batch.append_step(agent, &step),
            }
        }
        Entry {
            index,
            term,
            data: batch.into_bytes(),
            ..Entry::default()
        }
    }

    fn entries(path: &Path) -> Vec<Entry> {
        Journal::open(path).unwrap().1
    }

    #[test]
    fn entries_and_state_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, state) = Journal::open(&path).unwrap();
        assert_eq!(state, HardState::default());
        journal.append(&[entry(1, 1), entry(2, 2)]).unwrap();
        let state = HardState {
            term: 3,
            vote: 2,
            commit: 1,
        };
        journal.save_state(&state).unwrap();

        let (_, entries, saved) = Journal::open(&path).unwrap();
        assert_eq!(entries, [entry(1, 1), entry(2, 2)]);
        assert_eq!(records(&entries[0].data).unwrap(), sample());
        assert_eq!(saved, state);
    }

    #[test]
    fn damaged_tail_is_dropped() {
        // A process crash leaves part of a frame; a machine crash can leave zeros.
        let mut frame = Vec::new();
        push_frame(&mut frame, &entry(2, 1).encode_to_vec());
        for tail in [&frame[..10], &[0; 16]] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal");
            let (mut journal, _, _) = Journal::open(&path).unwrap();
            journal.append(&[entry(1, 1)]).unwrap();
            journal.file.write_all(tail).unwrap();

            let (mut journal, entries, _) = Journal::open(&path).unwrap();
            assert_eq!(entries, [entry(1, 1)]);

            journal.append(&[entry(2, 1)]).unwrap();
            assert_eq!(super::tests::entries(&path), [entry(1, 1), entry(2, 1)]);
        }
    }

    #[test]
    fn an_entry_is_all_or_nothing() {
        // A crash while an entry is written must not keep its first records.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _) = Journal::open(&path).unwrap();
        journal.append(&[entry(1, 1)]).unwrap();
        let len = journal.file.metadata().unwrap().len();
        journal.file.set_len(len - 1).unwrap();

        assert!(entries(&path).is_empty());
    }

    #[test]
    fn overwritten_entries_stay_gone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, _, _) = Journal::open(&path).unwrap();
        journal
            .append(&[entry(1, 1), entry(2, 1), entry(3, 1)])
            .unwrap();
        journal.append(&[entry(2, 2)]).unwrap();

        assert_eq!(entries(&path), [entry(1, 1), entry(2, 2)]);
    }
}
