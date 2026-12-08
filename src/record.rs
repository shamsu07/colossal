//! The contents of a log entry: events queued for agents, steps they ran, and capabilities granted
//! to them.
//!
//! An entry is a sequence of length-prefixed records: agent id, kind byte, then the record's body.
//! Integers are little-endian; byte strings carry a `u64` length.

use crate::agent::{AgentId, Handle, Output, Status, Step};
use crate::{Error, Result};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Record {
    Event(Vec<u8>),
    Step(Step),
    Grant { handle: Handle, target: AgentId },
}

/// One entry's records, encoded as they are added.
#[derive(Default)]
pub(crate) struct Batch(Vec<u8>);

impl Batch {
    pub(crate) fn append_event(&mut self, agent: AgentId, event: &[u8]) {
        let mut record = agent.0.to_le_bytes().to_vec();
        record.push(0);
        put_bytes(&mut record, event);
        put_bytes(&mut self.0, &record);
    }

    pub(crate) fn append_step(&mut self, agent: AgentId, step: &Step) {
        let mut record = agent.0.to_le_bytes().to_vec();
        record.push(1);
        encode_step(&mut record, step);
        put_bytes(&mut self.0, &record);
    }

    pub(crate) fn append_grant(&mut self, agent: AgentId, handle: Handle, target: AgentId) {
        let mut record = agent.0.to_le_bytes().to_vec();
        record.push(2);
        record.extend(handle.0.to_le_bytes());
        record.extend(target.0.to_le_bytes());
        put_bytes(&mut self.0, &record);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Vec<(AgentId, Record)>> {
    let mut entry = Reader(bytes);
    let mut records = Vec::new();
    while !entry.0.is_empty() {
        let mut record = Reader(entry.bytes()?);
        let agent = AgentId(record.u64()?);
        let record = match record.byte()? {
            0 => Record::Event(record.bytes()?.to_vec()),
            1 => Record::Step(decode_step(record)?),
            2 => Record::Grant {
                handle: Handle(record.u64()?),
                target: AgentId(record.u64()?),
            },
            _ => return Err(corrupt("unknown record kind")),
        };
        records.push((agent, record));
    }
    Ok(records)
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
                out.extend(to.0.to_le_bytes());
                put_bytes(out, message);
            }
        }
    }
}

fn decode_step(mut step: Reader<'_>) -> Result<Step> {
    let result = match step.byte()? {
        0 => None,
        1 => Some(step.bytes()?.to_vec()),
        _ => return Err(corrupt("unknown step input")),
    };
    let time = i64::from_le_bytes(step.array()?);
    let seed = step.array()?;
    let status = match step.byte()? {
        0 => Status::Waiting,
        1 => Status::Done,
        2 => Status::Failed,
        _ => return Err(corrupt("unknown step status")),
    };
    let mut outputs = Vec::new();
    while !step.0.is_empty() {
        outputs.push(match step.byte()? {
            0 => Output::Put {
                key: step.string()?,
                value: step.string()?,
            },
            1 => Output::Call(step.bytes()?.to_vec()),
            2 => Output::Send {
                to: Handle(step.u64()?),
                message: step.bytes()?.to_vec(),
            },
            _ => return Err(corrupt("unknown output kind")),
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

fn corrupt(what: &str) -> Error {
    Error::Corrupt(what.into())
}

/// Reads fields off the front of a record. Running out of bytes is corruption.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (head, tail) = self
            .0
            .split_first_chunk()
            .ok_or_else(|| corrupt("truncated field"))?;
        self.0 = tail;
        Ok(*head)
    }

    fn byte(&mut self) -> Result<u8> {
        let [byte] = self.array()?;
        Ok(byte)
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.u64()?;
        let len = usize::try_from(len).map_err(|_| corrupt("oversized field"))?;
        let (head, tail) = self
            .0
            .split_at_checked(len)
            .ok_or_else(|| corrupt("truncated field"))?;
        self.0 = tail;
        Ok(head)
    }

    fn string(&mut self) -> Result<String> {
        String::from_utf8(self.bytes()?.to_vec())
            .map_err(|_| corrupt("a key or value is not UTF-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<(AgentId, Record)> {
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
                    to: Handle(7),
                    message: b"counted".to_vec(),
                },
            ],
        };
        vec![
            (AgentId(1), Record::Event(b"increment".to_vec())),
            (AgentId(1), Record::Step(waiting)),
            (
                AgentId(2),
                Record::Grant {
                    handle: Handle(7),
                    target: AgentId(1),
                },
            ),
            (AgentId(2), Record::Step(done)),
        ]
    }

    fn encode(records: &[(AgentId, Record)]) -> Vec<u8> {
        let mut batch = Batch::default();
        for (agent, record) in records {
            match record {
                Record::Event(event) => batch.append_event(*agent, event),
                Record::Step(step) => batch.append_step(*agent, step),
                Record::Grant { handle, target } => batch.append_grant(*agent, *handle, *target),
            }
        }
        batch.into_bytes()
    }

    #[test]
    fn records_decode_as_they_were_encoded() {
        assert_eq!(decode(&encode(&sample())).unwrap(), sample());
    }

    #[test]
    fn a_truncated_record_is_corrupt() {
        let bytes = encode(&sample());
        let result = decode(&bytes[..bytes.len() - 1]);
        assert!(matches!(result, Err(Error::Corrupt(_))));
    }
}
