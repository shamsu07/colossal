//! The fields that records share with what a node sends its workers, gateways and peers, and the
//! frames that processes send each other.

use std::io::{self, Read, Write};

use crate::agent::{
    AgentId, Event, Handle, MAX_OUTPUTS, Output, Ran, Response, Status, Step, TenantId,
};
use crate::partition::{Letter, Partition};
use crate::{Error, Result};

/// A kind byte, 0 for a message and 1 for a bounce with its handle, then the bytes.
pub(crate) fn put_event(out: &mut Vec<u8>, event: &Event) {
    match event {
        Event::Message(message) => {
            out.push(0);
            put_bytes(out, message);
        }
        Event::Bounced { handle, message } => {
            out.push(1);
            out.extend(handle.0.to_le_bytes());
            put_bytes(out, message);
        }
    }
}

/// A count, then each tenant and its room.
pub(crate) fn put_rooms(out: &mut Vec<u8>, rooms: &[(TenantId, u64)]) {
    out.extend((rooms.len() as u64).to_le_bytes());
    for (tenant, room) in rooms {
        out.extend(tenant.0.to_le_bytes());
        out.extend(room.to_le_bytes());
    }
}

/// A kind byte, 0 for a message sent and 1 for a bounce, then its fields.
pub(crate) fn put_letter(out: &mut Vec<u8>, letter: &Letter) {
    match letter {
        Letter::Sent {
            sender,
            handle,
            message,
        } => {
            out.push(0);
            out.extend(sender.0.to_le_bytes());
            out.extend(handle.0.to_le_bytes());
            put_bytes(out, message);
        }
        Letter::Bounced { handle, message } => {
            out.push(1);
            out.extend(handle.0.to_le_bytes());
            put_bytes(out, message);
        }
    }
}

pub(crate) fn put_partition(out: &mut Vec<u8>, partition: Partition) {
    out.push(partition.depth);
    out.extend(partition.prefix.to_le_bytes());
}

pub(crate) fn encode_step(out: &mut Vec<u8>, step: &Step) {
    encode_inputs(out, step.response.as_ref(), step.time, step.seed);
    encode_outcome(out, step.status, &step.outputs);
}

/// What a step saw: the response it resumed with, if any, the time and its seed.
pub(crate) fn encode_inputs(
    out: &mut Vec<u8>,
    response: Option<&Response>,
    time: i64,
    seed: [u8; 32],
) {
    match response {
        None => out.push(0),
        Some(response) => put_response(out, response),
    }
    out.extend(time.to_le_bytes());
    out.extend(seed);
}

/// A kind byte, 1 for an answer and 2 for a failure, then its bytes.
pub(crate) fn put_response(out: &mut Vec<u8>, response: &Response) {
    let (kind, bytes) = match response {
        Response::Answer(result) => (1, result.as_slice()),
        Response::Failed(reason) => (2, reason.as_bytes()),
    };
    out.push(kind);
    put_bytes(out, bytes);
}

/// A step's status and outputs, which take the rest of the record.
pub(crate) fn encode_outcome(out: &mut Vec<u8>, status: Status, outputs: &[Output]) {
    out.push(match status {
        Status::Waiting => 0,
        Status::Done => 1,
        Status::Failed | Status::Refused => 2,
    });
    for output in outputs {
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
            Output::Called(digest) => {
                out.push(3);
                out.extend(digest);
            }
            Output::Send { to, message } => {
                out.push(2);
                out.extend(to.0.to_le_bytes());
                put_bytes(out, message);
            }
        }
    }
}

/// A step as the log holds it: the time, the seed and the bytes its request shares with an earlier
/// one, then the outcome.
pub(super) fn put_ran(out: &mut Vec<u8>, ran: &Ran) {
    out.extend(ran.time.to_le_bytes());
    out.extend(ran.seed);
    out.extend((ran.shared as u64).to_le_bytes());
    encode_outcome(out, ran.status, &ran.outputs);
}

pub(crate) fn decode_step(mut step: Reader<'_>) -> Result<Step> {
    let (response, time, seed) = decode_inputs(&mut step)?;
    let (status, outputs) = decode_bounded(step)?;
    Ok(Step {
        response,
        time,
        seed,
        status,
        outputs,
    })
}

pub(super) fn decode_ran(mut ran: Reader<'_>) -> Result<Ran> {
    let time = i64::from_le_bytes(ran.array()?);
    let seed = ran.array()?;
    let shared = usize::try_from(ran.u64()?).map_err(|_| corrupt("oversized request"))?;
    let (status, outputs) = decode_bounded(ran)?;
    Ok(Ran {
        time,
        seed,
        shared,
        status,
        outputs,
    })
}

fn decode_bounded(outcome: Reader<'_>) -> Result<(Status, Vec<Output>)> {
    if outcome.0.len() > 8 << 20 {
        return Err(corrupt("oversized step outcome"));
    }
    decode_outcome(outcome)
}

pub(crate) fn decode_inputs(step: &mut Reader<'_>) -> Result<(Option<Response>, i64, [u8; 32])> {
    let response = if step.0.first() == Some(&0) {
        step.byte()?;
        None
    } else {
        Some(step.response()?)
    };
    let time = i64::from_le_bytes(step.array()?);
    Ok((response, time, step.array()?))
}

pub(crate) fn decode_outcome(mut outcome: Reader<'_>) -> Result<(Status, Vec<Output>)> {
    let status = match outcome.byte()? {
        0 => Status::Waiting,
        1 => Status::Done,
        2 => Status::Failed,
        _ => return Err(corrupt("unknown step status")),
    };
    let mut outputs = Vec::new();
    while !outcome.0.is_empty() {
        if outputs.len() == MAX_OUTPUTS {
            return Err(corrupt("too many step outputs"));
        }
        outputs.push(match outcome.byte()? {
            0 => Output::Put {
                key: outcome.string()?,
                value: outcome.string()?,
            },
            1 => Output::Call(outcome.bytes()?.to_vec()),
            2 => Output::Send {
                to: Handle(outcome.u64()?),
                message: outcome.bytes()?.to_vec(),
            },
            3 => Output::Called(outcome.array()?),
            _ => return Err(corrupt("unknown output kind")),
        });
    }
    Ok((status, outputs))
}

pub(crate) fn put_u64s<const N: usize>(out: &mut Vec<u8>, fields: [u64; N]) {
    for field in fields {
        out.extend(field.to_le_bytes());
    }
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u64).to_le_bytes());
    out.extend(bytes);
}

/// In one write, so the reader wakes once.
pub(crate) fn write_frame(output: &mut impl Write, frame: &[u8]) -> io::Result<()> {
    let mut framed = Vec::with_capacity(8 + frame.len());
    put_bytes(&mut framed, frame);
    output.write_all(&framed)?;
    output.flush()
}

pub(crate) fn read_frame(input: &mut impl Read, max: u64) -> io::Result<Vec<u8>> {
    let mut len = [0; 8];
    input.read_exact(&mut len)?;
    let len = u64::from_le_bytes(len);
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a frame of {len} bytes"),
        ));
    }
    let mut frame = vec![0; usize::try_from(len).map_err(io::Error::other)?];
    input.read_exact(&mut frame)?;
    Ok(frame)
}

pub(super) fn corrupt(what: &str) -> Error {
    Error::Corrupt(format!("record: {what}"))
}

/// Reads fields off the front of a record. Running out of bytes is corruption.
pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (head, tail) = self
            .0
            .split_first_chunk()
            .ok_or_else(|| corrupt("truncated field"))?;
        self.0 = tail;
        Ok(*head)
    }

    pub(crate) fn byte(&mut self) -> Result<u8> {
        let [byte] = self.array()?;
        Ok(byte)
    }

    pub(crate) fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    pub(crate) fn u128(&mut self) -> Result<u128> {
        Ok(u128::from_le_bytes(self.array()?))
    }

    pub(crate) fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.u64()?;
        let len = usize::try_from(len).map_err(|_| corrupt("oversized field"))?;
        let (head, tail) = self
            .0
            .split_at_checked(len)
            .ok_or_else(|| corrupt("truncated field"))?;
        self.0 = tail;
        Ok(head)
    }

    pub(crate) fn partition(&mut self) -> Result<Partition> {
        Ok(Partition {
            depth: self.byte()?,
            prefix: self.u64()?,
        })
    }

    pub(crate) fn rooms(&mut self) -> Result<Vec<(TenantId, u64)>> {
        (0..self.u64()?)
            .map(|_| Ok((TenantId(self.u64()?), self.u64()?)))
            .collect()
    }

    pub(crate) fn event(&mut self) -> Result<Event> {
        Ok(match self.byte()? {
            0 => Event::Message(self.bytes()?.to_vec()),
            1 => Event::Bounced {
                handle: Handle(self.u64()?),
                message: self.bytes()?.to_vec(),
            },
            _ => return Err(corrupt("unknown event kind")),
        })
    }

    pub(crate) fn response(&mut self) -> Result<Response> {
        Ok(match self.byte()? {
            1 => Response::Answer(self.bytes()?.to_vec()),
            2 => Response::Failed(self.string()?),
            _ => return Err(corrupt("unknown response kind")),
        })
    }

    pub(crate) fn letter(&mut self) -> Result<Letter> {
        Ok(match self.byte()? {
            0 => Letter::Sent {
                sender: AgentId(self.u64()?),
                handle: Handle(self.u64()?),
                message: self.bytes()?.to_vec(),
            },
            1 => Letter::Bounced {
                handle: Handle(self.u64()?),
                message: self.bytes()?.to_vec(),
            },
            _ => return Err(corrupt("unknown letter kind")),
        })
    }

    pub(crate) fn string(&mut self) -> Result<String> {
        String::from_utf8(self.bytes()?.to_vec())
            .map_err(|_| corrupt("a key or value is not UTF-8"))
    }
}
