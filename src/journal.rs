//! The journal: a node's Raft log, and the term and vote that go with it.
//!
//! The log is one append-only file of entries. An entry is a batch of records, each an event queued
//! for an agent or a step an agent ran, tagged with the agent's id. An entry is written as one
//! frame: a CRC-32 checksum, a length, and the entry's term and records; the checksum covers the
//! length and the body. [`Journal::append`] returns once its entries are durable. So a crash can
//! only damage the last frame, which was never acknowledged. A process crash leaves part of it; a
//! machine crash can leave garbage. Opening the journal drops everything from the first frame that
//! is incomplete or fails its checksum, which makes every entry all or nothing.
//!
//! The term and vote live in a small file next to the log, replaced whole on every change.
//!
//! After a write fails, the files may not match memory: the journal must not be used again until
//! it is reopened.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use wasmtime::{Result, bail, format_err};

use crate::agent::{Output, Status, Step};

/// A node's log, term and vote, on disk and in memory.
pub struct Journal {
    file: File,
    vote_path: PathBuf,
    /// Every entry in the log, oldest first. Entry `i` has index `i + 1`.
    entries: Vec<Entry>,
    /// The latest term the node has seen, and whom it voted for in that term.
    term: u64,
    vote: Option<u64>,
}

/// An entry of the log: a batch of records, and the term of the leader that made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub term: u64,
    pub records: Vec<u8>,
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
    /// Opens the log at `path`, creating it if needed, with its term and vote next to it.
    pub fn open(path: &Path) -> Result<Self> {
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
        let mut rest = bytes.as_slice();
        while let Some(body) = next_frame(&mut rest) {
            let (term, records) = body
                .split_first_chunk::<8>()
                .ok_or_else(|| format_err!("corrupt journal: entry without a term"))?;
            entries.push(Entry {
                term: u64::from_le_bytes(*term),
                records: records.to_vec(),
            });
        }
        file.set_len(u64::try_from(bytes.len() - rest.len())?)?;

        let vote_path = path.with_extension("vote");
        let (term, vote) = match fs::read(&vote_path) {
            Ok(bytes) => decode_vote(&bytes)?,
            Err(err) if err.kind() == ErrorKind::NotFound => (0, None),
            Err(err) => return Err(err.into()),
        };
        Ok(Self {
            file,
            vote_path,
            entries,
            term,
            vote,
        })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn term(&self) -> u64 {
        self.term
    }

    pub fn vote(&self) -> Option<u64> {
        self.vote
    }

    /// Appends `entries` to the log and returns once they are on disk.
    pub fn append(&mut self, entries: Vec<Entry>) -> Result<()> {
        let mut frames = Vec::new();
        for entry in &entries {
            push_frame(&mut frames, &[&entry.term.to_le_bytes(), &entry.records]);
        }
        self.file.write_all(&frames)?;
        self.file.sync_data()?;
        self.entries.extend(entries);
        Ok(())
    }

    /// Drops every entry after the first `len`. It reaches the disk with the next append.
    pub fn truncate(&mut self, len: usize) -> Result<()> {
        let kept: usize = self.entries[..len]
            .iter()
            .map(|entry| FRAME_HEADER + 8 + entry.records.len())
            .sum();
        self.file.set_len(u64::try_from(kept)?)?;
        self.entries.truncate(len);
        Ok(())
    }

    /// Records, durably, that the node has seen `term` and voted for `vote` in it.
    pub fn set_term(&mut self, term: u64, vote: Option<u64>) -> Result<()> {
        let mut bytes = term.to_le_bytes().to_vec();
        if let Some(vote) = vote {
            bytes.extend(vote.to_le_bytes());
        }
        // The file is replaced whole, so a crash leaves either the old vote or the new one.
        let new = self.vote_path.with_extension("vote-new");
        let mut file = File::create(&new)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&new, &self.vote_path)?;
        sync_dir(&self.vote_path)?;
        self.term = term;
        self.vote = vote;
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

/// A vote file holds the term, then the node voted for, if any.
fn decode_vote(bytes: &[u8]) -> Result<(u64, Option<u64>)> {
    let (term, vote) = bytes
        .split_first_chunk::<8>()
        .ok_or_else(|| format_err!("corrupt vote file"))?;
    let vote = match vote {
        [] => None,
        vote => Some(u64::from_le_bytes(vote.try_into()?)),
    };
    Ok((u64::from_le_bytes(*term), vote))
}

/// The checksum and the length in front of every frame.
const FRAME_HEADER: usize = 4 + 8;

fn push_frame(out: &mut Vec<u8>, body: &[&[u8]]) {
    let len = (body.iter().map(|part| part.len()).sum::<usize>() as u64).to_le_bytes();
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&len);
    body.iter().for_each(|part| hasher.update(part));
    out.extend(hasher.finalize().to_le_bytes());
    out.extend(len);
    body.iter().for_each(|part| out.extend(*part));
}

/// Splits the next intact frame off `rest` and returns its body, or returns `None` at the end of
/// the log or at a damaged frame.
fn next_frame<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (crc, after_crc) = rest.split_first_chunk::<4>()?;
    let (len, after_len) = after_crc.split_first_chunk::<8>()?;
    let body = after_len.get(..usize::try_from(u64::from_le_bytes(*len)).ok()?)?;
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(len);
    hasher.update(body);
    if hasher.finalize() != u32::from_le_bytes(*crc) {
        return None;
    }
    *rest = &after_len[body.len()..];
    Some(body)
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

    /// The sample records as one entry of `term`.
    fn entry(term: u64) -> Entry {
        let mut batch = Batch::default();
        for (agent, record) in sample() {
            match record {
                Record::Event(event) => batch.append_event(agent, &event),
                Record::Step(step) => batch.append_step(agent, &step),
            }
        }
        Entry {
            term,
            records: batch.into_bytes(),
        }
    }

    #[test]
    fn entries_and_votes_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = Journal::open(&path).unwrap();
        assert_eq!((journal.term(), journal.vote()), (0, None));
        journal.append(vec![entry(1), entry(2)]).unwrap();
        journal.set_term(3, Some(2)).unwrap();

        let journal = Journal::open(&path).unwrap();
        assert_eq!(journal.entries(), [entry(1), entry(2)]);
        assert_eq!(records(&journal.entries()[0].records).unwrap(), sample());
        assert_eq!((journal.term(), journal.vote()), (3, Some(2)));
    }

    #[test]
    fn damaged_tail_is_dropped() {
        // A process crash leaves part of a frame; a machine crash can leave zeros.
        let mut frame = Vec::new();
        push_frame(&mut frame, &[b"an entry that was never acknowledged"]);
        for tail in [&frame[..10], &[0; 16]] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal");
            let mut journal = Journal::open(&path).unwrap();
            journal.append(vec![entry(1)]).unwrap();
            journal.file.write_all(tail).unwrap();

            let mut journal = Journal::open(&path).unwrap();
            assert_eq!(journal.entries(), [entry(1)]);

            journal.append(vec![entry(2)]).unwrap();
            let journal = Journal::open(&path).unwrap();
            assert_eq!(journal.entries(), [entry(1), entry(2)]);
        }
    }

    #[test]
    fn an_entry_is_all_or_nothing() {
        // A crash while an entry is written must not keep its first records.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = Journal::open(&path).unwrap();
        journal.append(vec![entry(1)]).unwrap();
        let len = journal.file.metadata().unwrap().len();
        journal.file.set_len(len - 1).unwrap();

        assert!(Journal::open(&path).unwrap().entries().is_empty());
    }

    #[test]
    fn truncated_entries_stay_gone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut journal = Journal::open(&path).unwrap();
        journal.append(vec![entry(1), entry(1), entry(1)]).unwrap();
        journal.truncate(1).unwrap();
        journal.append(vec![entry(2)]).unwrap();

        assert_eq!(
            Journal::open(&path).unwrap().entries(),
            [entry(1), entry(2)]
        );
    }
}
