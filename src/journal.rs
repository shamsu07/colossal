//! The journal: one append-only file of records for all of a runtime's agents, and the only source
//! of truth.
//!
//! A record is an event queued for an agent or a step an agent ran. Each is framed with a CRC-32
//! checksum and a length; the checksum covers both the length and the record. Records collect in
//! memory and reach the disk in batches: [`Journal::sync`] writes them and returns once they are
//! durable, and nothing a record caused is released before that. So a crash can only damage the
//! unacknowledged tail. A process crash leaves part of a frame; a machine crash can leave garbage.
//! Opening the journal drops everything from the first frame that is incomplete or fails its
//! checksum.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

use wasmtime::{Result, bail};

use crate::agent::{Output, Status, Step};

/// An open journal file, positioned for appending.
pub struct Journal {
    file: File,
    /// Frames appended since the last sync.
    unsynced: Vec<u8>,
}

/// A journaled record of one agent.
#[derive(Debug, PartialEq, Eq)]
pub enum Record {
    /// An event queued for the agent.
    Event(Vec<u8>),
    /// A step the agent ran.
    Step(Step),
}

impl Journal {
    /// Opens the journal at `path`, creating it if needed, and returns every intact record in it
    /// with the id of its agent.
    pub fn open(path: &Path) -> Result<(Self, Vec<(u64, Record)>)> {
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(path)?;
        // A new file survives a machine crash only once its directory entry is on disk too.
        let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
        File::open(dir.unwrap_or(Path::new(".")))?.sync_all()?;

        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let mut records = Vec::new();
        let mut rest = bytes.as_slice();
        while let Some(body) = next_frame(&mut rest) {
            records.push(decode(body)?);
        }
        file.set_len(u64::try_from(bytes.len() - rest.len())?)?;
        let journal = Self {
            file,
            unsynced: Vec::new(),
        };
        Ok((journal, records))
    }

    /// Appends an event queued for `agent`.
    pub fn append_event(&mut self, agent: u64, event: &[u8]) {
        let mut body = agent.to_le_bytes().to_vec();
        body.push(0);
        put_bytes(&mut body, event);
        push_frame(&mut self.unsynced, &body);
    }

    /// Appends a step `agent` ran.
    pub fn append_step(&mut self, agent: u64, step: &Step) {
        let mut body = agent.to_le_bytes().to_vec();
        body.push(1);
        encode_step(&mut body, step);
        push_frame(&mut self.unsynced, &body);
    }

    /// Writes the appended records and returns once they are on disk.
    ///
    /// After an error the file may end in a partial frame, and records appended after it would be
    /// lost on the next open. The journal must not be used again until it is reopened.
    pub fn sync(&mut self) -> Result<()> {
        if self.unsynced.is_empty() {
            return Ok(());
        }
        self.file.write_all(&self.unsynced)?;
        self.file.sync_data()?;
        self.unsynced.clear();
        Ok(())
    }
}

fn push_frame(out: &mut Vec<u8>, body: &[u8]) {
    let len = (body.len() as u64).to_le_bytes();
    out.extend(checksum(&len, body).to_le_bytes());
    out.extend(len);
    out.extend(body);
}

/// Splits the next intact frame off `rest` and returns its body, or returns `None` at the end of
/// the journal or at a damaged frame.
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
    put_bytes(out, &step.input);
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
    let input = take_bytes(&mut body)?.to_vec();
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
            _ => bail!("corrupt journal: unknown output kind"),
        });
    }
    Ok(Step {
        input,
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
            input: b"\0increment".to_vec(),
            time: 1_700_000_000_000_000_000,
            seed: [7; 32],
            status: Status::Waiting,
            outputs: vec![Output::Call(b"amount".to_vec())],
        };
        let done = Step {
            input: b"\x011".to_vec(),
            time: 1_700_000_000_500_000_000,
            seed: [9; 32],
            status: Status::Done,
            outputs: vec![Output::Put {
                key: "count".into(),
                value: "1".into(),
            }],
        };
        vec![
            (1, Record::Event(b"increment".to_vec())),
            (1, Record::Step(waiting)),
            (2, Record::Step(done)),
        ]
    }

    fn append(journal: &mut Journal, records: &[(u64, Record)]) {
        for (agent, record) in records {
            match record {
                Record::Event(event) => journal.append_event(*agent, event),
                Record::Step(step) => journal.append_step(*agent, step),
            }
        }
        journal.sync().unwrap();
    }

    #[test]
    fn records_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, records) = Journal::open(&path).unwrap();
        assert!(records.is_empty());
        append(&mut journal, &sample());

        let (_, records) = Journal::open(&path).unwrap();
        assert_eq!(records, sample());
    }

    #[test]
    fn damaged_tail_is_dropped() {
        // A process crash leaves part of a frame; a machine crash can leave zeros.
        let mut frame = Vec::new();
        push_frame(&mut frame, b"a record that was never acknowledged");
        for tail in [&frame[..10], &[0; 16]] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal");
            let (mut journal, _) = Journal::open(&path).unwrap();
            append(&mut journal, &sample()[..1]);
            journal.file.write_all(tail).unwrap();

            let (mut journal, records) = Journal::open(&path).unwrap();
            assert_eq!(records, sample()[..1]);

            append(&mut journal, &sample()[1..]);
            let (_, records) = Journal::open(&path).unwrap();
            assert_eq!(records, sample());
        }
    }
}
