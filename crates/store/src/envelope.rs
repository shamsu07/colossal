//! What is around everything that goes to a disk or a peer: a checksum, what it is, and in which
//! format. Numbers are little-endian.
//!
//! | Bytes | |
//! |---|---|
//! | 4 | CRC-32 of all that follows |
//! | 1 | The kind |
//! | 1 | The version of the kind's format |
//! | 2 | Flags, for what has to be undone before the content can be read: 1 packed, 2 sealed |
//!
//! Nothing is packed or sealed yet, so this program knows no flag. A sealed content will begin with
//! the number of its key and a nonce.
//!
//! The content is in [postcard](https://postcard.jamesmunns.com)'s format, where a variant is the
//! number of its place and a struct is its fields. So any change to a type that is stored needs a
//! new version, and `formats.rs` notices one that was forgotten.

use colossal_core::{Record, Row, Rows, Time};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::partition::{OwnerCount, Partition};
use crate::{Error, Result};

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Record = 1,
    Row = 2,
    /// A part of a copy of the state.
    Piece = 3,
}

const VERSION: u8 = 1;
const FLAGS: u16 = 0;

/// Appends an envelope with what `content` writes.
pub(crate) fn wrap(kind: Kind, out: &mut Vec<u8>, content: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend([0; 4]);
    out.extend([kind as u8, VERSION]);
    out.extend(FLAGS.to_le_bytes());
    content(out);
    let checksum = crc32fast::hash(&out[start + 4..]);
    out[start..start + 4].copy_from_slice(&checksum.to_le_bytes());
}

/// The content of an envelope, if it is whole and of this kind.
pub(crate) fn unwrap(kind: Kind, bytes: &[u8]) -> Result<&[u8]> {
    const DAMAGED: Error = Error::Damaged("envelope");
    let (checksum, rest) = bytes.split_first_chunk().ok_or(DAMAGED)?;
    if u32::from_le_bytes(*checksum) != crc32fast::hash(rest) {
        return Err(DAMAGED);
    }
    let (&[found, version, low, high], content) = rest.split_first_chunk().ok_or(DAMAGED)?;
    let unknown = |what, number| Err(Error::Unknown { what, number });
    if found != kind as u8 {
        return unknown("kind", found.into());
    }
    if version != VERSION {
        return unknown("version", version.into());
    }
    match u16::from_le_bytes([low, high]) {
        FLAGS => Ok(content),
        flags => unknown("flags", flags),
    }
}

pub(crate) fn put(content: &impl Serialize, out: &mut Vec<u8>) {
    let bytes = std::mem::take(out);
    *out = postcard::to_extend(content, bytes).expect("a Vec takes everything");
}

/// Reads all of `bytes`. A length that they claim gets at most a megabyte before its content is read.
fn read<T: DeserializeOwned>(bytes: &[u8], what: &'static str) -> Result<T> {
    match postcard::take_from_bytes(bytes) {
        Ok((content, [])) => Ok(content),
        Ok(_) | Err(_) => Err(Error::Damaged(what)),
    }
}

pub(crate) fn encode_row(row: &Row, out: &mut Vec<u8>) {
    wrap(Kind::Row, out, |out| put(row, out));
}

pub(crate) fn decode_row(bytes: &[u8]) -> Result<Row> {
    read(unwrap(Kind::Row, bytes)?, "row")
}

/// What is written of a record around the record itself. Its number is its place in the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub partition: Partition,
    pub owner: OwnerCount,
    pub time: Time,
}

/// Appends a record behind the length of its envelope, so that several can lie in one entry of the
/// log. The rows are those that the record will be applied to, as far as it is about them.
pub fn encode_record(
    _rows: &dyn Rows,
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
    wrap(Kind::Record, out, |out| put(&(stamp, record), out));
    let length = u32::try_from(out.len() - start - 4).expect("a record is far below 4 GB");
    out[start..start + 4].copy_from_slice(&length.to_le_bytes());
    Ok(())
}

/// Whether these bytes are one whole record of a kind that this program knows, as far as that shows
/// without the rows.
pub fn is_record(mut bytes: &[u8]) -> bool {
    take_record(&mut bytes).is_ok() && bytes.is_empty()
}

/// Takes a record off the front of `bytes`. The rows are those that the records before it lead to.
/// After an error the log can't be read on.
pub fn decode_record(_rows: &dyn Rows, bytes: &mut &[u8]) -> Result<(Stamp, Record)> {
    take_record(bytes)
}

fn take_record(bytes: &mut &[u8]) -> Result<(Stamp, Record)> {
    const CUT: Error = Error::Damaged("record, which is cut off");
    let (length, rest) = bytes.split_first_chunk().ok_or(CUT)?;
    let length = usize::try_from(u32::from_le_bytes(*length)).map_err(|_| CUT)?;
    let (envelope, rest) = rest.split_at_checked(length).ok_or(CUT)?;
    let (stamp, record): (Stamp, Record) = read(unwrap(Kind::Record, envelope)?, "record")?;
    if stamp.partition != Partition::of_record(&record) {
        return Err(Error::Damaged("record, which is in the wrong partition"));
    }
    *bytes = rest;
    Ok((stamp, record))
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
        assert_eq!(unknown(&with(6, 1)), ("flags", 1));
        assert_eq!(unknown(&with(7, 1)), ("flags", 0x100));
    }

    #[test]
    fn only_a_whole_record_is_one() {
        let bytes = record();
        assert!(is_record(&bytes));
        assert!(!is_record(&[]));
        assert!(!is_record(&bytes[..bytes.len() - 1]));
        assert!(!is_record(&[&*bytes, &*bytes].concat()));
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
