//! The journal: an append-only file of steps, and the only source of truth for an agent.
//!
//! Each record is a frame: a CRC-32 checksum, a length, and the encoded step. The checksum covers
//! the length and the step. An append is synced to disk before its step's outputs are released,
//! so a crash can only damage the unacknowledged tail: a process crash leaves part of a frame, a
//! machine crash can leave garbage. Opening the journal drops everything from the first frame that
//! is incomplete or fails its checksum.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

use wasmtime::{Result, bail};

use crate::{Output, Status, Step};

/// An open journal file, positioned for appending.
pub struct Journal {
    file: File,
    /// Set when an append failed. The file may then end in a partial frame, so appending after it
    /// would hide later steps from the next open.
    broken: bool,
}

impl Journal {
    /// Opens the journal at `path`, creating it if needed, and returns every complete step in it.
    pub fn open(path: &Path) -> Result<(Self, Vec<Step>)> {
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
        let mut steps = Vec::new();
        let mut rest = bytes.as_slice();
        while let Some(body) = next_frame(&mut rest) {
            steps.push(decode(body)?);
        }
        file.set_len(u64::try_from(bytes.len() - rest.len())?)?;
        let journal = Self {
            file,
            broken: false,
        };
        Ok((journal, steps))
    }

    /// Appends `step` and returns once it is on disk.
    pub fn append(&mut self, step: &Step) -> Result<()> {
        if self.broken {
            bail!("an earlier append failed; reopen the journal");
        }
        let frame = frame(step)?;
        let written = self
            .file
            .write_all(&frame)
            .and_then(|()| self.file.sync_data());
        self.broken = written.is_err();
        Ok(written?)
    }
}

fn frame(step: &Step) -> Result<Vec<u8>> {
    let body = encode(step);
    let mut checked = u32::try_from(body.len())?.to_le_bytes().to_vec();
    checked.extend(body);
    let mut frame = crc32fast::hash(&checked).to_le_bytes().to_vec();
    frame.extend(checked);
    Ok(frame)
}

/// Splits the next intact frame off `rest` and returns its body, or returns `None` at the end of
/// the journal or at a damaged frame.
fn next_frame<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (crc, after_crc) = rest.split_first_chunk::<4>()?;
    let (len, _) = after_crc.split_first_chunk::<4>()?;
    let checked = after_crc.get(..4 + usize::try_from(u32::from_le_bytes(*len)).ok()?)?;
    if crc32fast::hash(checked) != u32::from_le_bytes(*crc) {
        return None;
    }
    *rest = &after_crc[checked.len()..];
    Some(&checked[4..])
}

fn encode(step: &Step) -> Vec<u8> {
    let mut out = vec![match step.status {
        Status::Waiting => 0,
        Status::Done => 1,
        Status::Failed => 2,
    }];
    put_bytes(&mut out, &step.input);
    for output in &step.outputs {
        match output {
            Output::Put { key, value } => {
                out.push(0);
                put_bytes(&mut out, key.as_bytes());
                put_bytes(&mut out, value.as_bytes());
            }
            Output::Call(request) => {
                out.push(1);
                put_bytes(&mut out, request);
            }
        }
    }
    out
}

fn decode(mut body: &[u8]) -> Result<Step> {
    let status = match take(&mut body, 1)? {
        [0] => Status::Waiting,
        [1] => Status::Done,
        [2] => Status::Failed,
        _ => bail!("corrupt journal: unknown step status"),
    };
    let input = take_bytes(&mut body)?.to_vec();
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
        status,
        outputs,
    })
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).expect("journal fields come from 32-bit Wasm memory");
    out.extend(len.to_le_bytes());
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
    let len = take(body, 4)?;
    let len = u32::from_le_bytes(len.try_into()?);
    take(body, usize::try_from(len)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Step> {
        vec![
            Step {
                input: b"\0greet".to_vec(),
                status: Status::Waiting,
                outputs: vec![Output::Call(b"name".to_vec())],
            },
            Step {
                input: b"\x01world".to_vec(),
                status: Status::Done,
                outputs: vec![Output::Put {
                    key: "message".into(),
                    value: "Hello, world".into(),
                }],
            },
        ]
    }

    #[test]
    fn steps_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let (mut journal, steps) = Journal::open(&path).unwrap();
        assert!(steps.is_empty());
        for step in sample() {
            journal.append(&step).unwrap();
        }

        let (_, steps) = Journal::open(&path).unwrap();
        assert_eq!(steps, sample());
    }

    #[test]
    fn damaged_tail_is_dropped() {
        // A process crash leaves part of a frame; a machine crash can leave zeros.
        let partial = frame(&sample()[1]).unwrap();
        for tail in [&partial[..10], &[0; 16]] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal");
            let (mut journal, _) = Journal::open(&path).unwrap();
            journal.append(&sample()[0]).unwrap();
            journal.file.write_all(tail).unwrap();

            let (mut journal, steps) = Journal::open(&path).unwrap();
            assert_eq!(steps, sample()[..1]);

            journal.append(&sample()[1]).unwrap();
            let (_, steps) = Journal::open(&path).unwrap();
            assert_eq!(steps, sample());
        }
    }
}
