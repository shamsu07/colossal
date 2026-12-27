//! The bytes of records, as they lie in the log.
//!
//! The log is written three times and sent twice, and most of it would be texts that it has already.
//! So a record is packed if that makes it smaller. What a step of an open turn asks for is packed
//! [`against`](crate::against) rows of its turn, since a request to a model repeats the one before
//! and the answers since. Everything else is only squeezed. In both cases the rows are those that
//! the records before this one lead to, so a record can be read only in its place.

use colossal_core::{Record, Rows, Step, StepResult, Time};
use serde::{Deserialize, Serialize};

use crate::against::{Against, next_of};
use crate::envelope::{Form, Kind, put, read, unwrap_any, wrap_as};
use crate::partition::{OwnerCount, Partition};
use crate::squeeze::{LENGTHS, Original, Squeezed, squeeze, unsqueeze};
use crate::{Error, Result};

/// What is written of a record around the record itself. Its number is its place in the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub partition: Partition,
    pub owner: OwnerCount,
    pub time: Time,
}

/// What can be read of a packed record without the rows. The rest follows.
#[derive(Debug, Serialize, Deserialize)]
struct Head {
    stamp: Stamp,
    packed: Packed,
    original: Original,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Packed {
    /// The rest is the record.
    Record,
    /// The rest is what this step asked for, and here it asks for nothing.
    Result(Box<Step>, Against),
}

/// Appends a record behind the length of its envelope, so that several can lie in one entry of the
/// log. The rows are those that the record will be applied to, as far as it is about them: a step's
/// is written when the one before it is applied.
pub fn encode_record(
    rows: &dyn Rows,
    (owner, time): (OwnerCount, Time),
    record: &Record,
    out: &mut Vec<u8>,
) -> Result<()> {
    let stamp = Stamp {
        partition: Partition::of_record(record),
        owner,
        time,
    };
    let start = out.len();
    out.extend([0; 4]);
    match pack(rows, record)? {
        Some((packed, Squeezed { original, bytes })) => {
            let head = Head {
                stamp,
                packed,
                original,
            };
            wrap_as(Form::Packed, Kind::Record, out, |out| {
                put(&head, out);
                out.extend(bytes);
            });
        }
        None => wrap_as(Form::Plain, Kind::Record, out, |out| {
            put(&(stamp, record), out);
        }),
    }
    let length = u32::try_from(out.len() - start - 4).expect("a record is far below 4 GB");
    out[start..start + 4].copy_from_slice(&length.to_le_bytes());
    Ok(())
}

/// `None` if the record had better stay as it is.
fn pack(rows: &dyn Rows, record: &Record) -> Result<Option<(Packed, Squeezed)>> {
    let mut plain = Vec::new();
    if let Record::Step(step) = record {
        put(&step.result, &mut plain);
        if !LENGTHS.contains(&plain.len()) {
            return Ok(None);
        }
        if let Some((against, base)) = Against::choose(rows, step, plain.len())? {
            let packed = Packed::Result(Box::new(without_result(step)), against);
            return Ok(squeeze(&plain, &base).map(|squeezed| (packed, squeezed)));
        }
        plain.clear();
    }
    put(record, &mut plain);
    Ok(squeeze(&plain, &[]).map(|squeezed| (Packed::Record, squeezed)))
}

fn without_result(step: &Step) -> Step {
    Step {
        agent: step.agent,
        turn: step.turn,
        step: step.step,
        given: step.given.clone(),
        events: step.events,
        ran: step.ran,
        digest: step.digest,
        result: StepResult::Open(Vec::new()),
    }
}

/// Takes a record off the front of `bytes`. The rows are those that the records before it lead to.
/// After an error the log can't be read on.
///
/// A step that doesn't come next any more may lack what it asked for. The core refuses it all the
/// same.
pub fn decode_record(rows: &dyn Rows, bytes: &mut &[u8]) -> Result<(Stamp, Record)> {
    let (stamp, record) = match take(bytes)? {
        Taken::Plain(stamp, record) => (stamp, record),
        Taken::Packed(head, rest) => (head.stamp, unpack(rows, head, rest)?),
    };
    if stamp.partition != Partition::of_record(&record) {
        return Err(Error::Damaged("record, which is in the wrong partition"));
    }
    Ok((stamp, record))
}

fn unpack(
    rows: &dyn Rows,
    Head {
        packed, original, ..
    }: Head,
    rest: &[u8],
) -> Result<Record> {
    match packed {
        Packed::Record => read(&unsqueeze(rest, &[], original)?, "record"),
        Packed::Result(mut step, against) => {
            if next_of(rows, &step)?.is_some() {
                let base = against.read(rows, &step)?;
                step.result = read(&unsqueeze(rest, &base, original)?, "step")?;
            }
            Ok(Record::Step(*step))
        }
    }
}

/// Whether these bytes are one whole record of a kind that this program knows, as far as that shows
/// without the rows.
pub fn is_record(mut bytes: &[u8]) -> bool {
    take(&mut bytes).is_ok() && bytes.is_empty()
}

enum Taken<'a> {
    Plain(Stamp, Record),
    /// With the rest.
    Packed(Head, &'a [u8]),
}

fn take<'a>(bytes: &mut &'a [u8]) -> Result<Taken<'a>> {
    const CUT: Error = Error::Damaged("record, which is cut off");
    let (length, rest) = bytes.split_first_chunk().ok_or(CUT)?;
    let length = usize::try_from(u32::from_le_bytes(*length)).map_err(|_| CUT)?;
    let (envelope, after) = rest.split_at_checked(length).ok_or(CUT)?;
    let taken = match unwrap_any(Kind::Record, envelope)? {
        (Form::Plain, content) => {
            let (stamp, record) = read(content, "record")?;
            Taken::Plain(stamp, record)
        }
        (Form::Packed, content) => {
            const HEAD: Error = Error::Damaged("head of a packed record");
            let (head, rest) = postcard::take_from_bytes::<Head>(content).map_err(|_| HEAD)?;
            Taken::Packed(head, rest)
        }
    };
    *bytes = after;
    Ok(taken)
}

#[cfg(test)]
mod tests {
    use colossal_core::testing::State;
    use colossal_core::{AgentId, AgentRef, RecordNumber, StepNumber, StuckCause, TurnNumber};

    use super::*;

    fn decode(bytes: &mut &[u8]) -> Result<(Stamp, Record)> {
        decode_record(&State::new(), bytes)
    }

    fn record() -> Vec<u8> {
        let agent = AgentRef {
            id: AgentId(u128::MAX),
            birth: RecordNumber(7),
        };
        let mut bytes = Vec::new();
        let stuck = Record::Stuck {
            agent,
            turn: TurnNumber(1),
            step: StepNumber(1),
            cause: StuckCause::Crashed,
        };
        encode_record(&State::new(), (OwnerCount(1), Time(5)), &stuck, &mut bytes).unwrap();
        bytes
    }

    /// Changes a byte of the envelope and makes its checksum right again.
    fn with(place: usize, byte: u8) -> Vec<u8> {
        let mut bytes = record();
        bytes[4 + place] = byte;
        let checksum = crc32fast::hash(&bytes[8..]);
        bytes[4..8].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    fn unknown(bytes: &[u8]) -> (&'static str, u16) {
        match decode(&mut &*bytes) {
            Err(Error::Unknown { what, number }) => (what, number),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn what_a_newer_program_wrote_stops_the_reader() {
        assert_eq!(unknown(&with(4, 9)), ("kind", 9));
        assert_eq!(unknown(&with(5, 2)), ("version", 2));
        assert_eq!(unknown(&with(6, 2)), ("flags", 2));
        assert_eq!(unknown(&with(7, 1)), ("flags", 0x100));
    }

    #[test]
    fn only_a_whole_record_is_one() {
        let bytes = record();
        assert!(is_record(&bytes));
        assert!(!is_record(&[]));
        assert!(!is_record(&bytes[..bytes.len() - 1]));
        assert!(!is_record(&[&*bytes, &*bytes].concat()));
        assert!(!is_record(&with(6, 1)), "it isn't packed");
    }

    #[test]
    fn records_in_one_entry_are_read_one_by_one() {
        let bytes = [record(), record()].concat();
        let mut rest = &bytes[..];
        let (stamp, first) = decode(&mut rest).unwrap();
        assert_eq!((stamp.owner, stamp.time), (OwnerCount(1), Time(5)));
        assert_eq!(decode(&mut rest).unwrap().1, first);
        assert!(rest.is_empty());
    }

    #[test]
    fn a_record_with_any_bit_flipped_or_byte_missing_is_refused() {
        let bytes = record();
        for bit in 0..bytes.len() * 8 {
            let mut damaged = bytes.clone();
            damaged[bit / 8] ^= 1 << (bit % 8);
            assert!(decode(&mut &*damaged).is_err(), "bit {bit}");
        }
        for length in 0..bytes.len() {
            assert!(decode(&mut &bytes[..length]).is_err());
        }
    }

    #[test]
    fn a_record_in_the_wrong_partition_is_refused() {
        assert!(matches!(decode(&mut &*with(8, 3)), Err(Error::Damaged(_))));
    }
}
