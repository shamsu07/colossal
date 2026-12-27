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
//! Only records are packed. Nothing is sealed yet, so this program doesn't know that flag. A sealed
//! content will begin with the number of its key and a nonce.
//!
//! The content is in [postcard](https://postcard.jamesmunns.com)'s format, where a variant is the
//! number of its place and a struct is its fields. So any change to a type that is stored needs a
//! new version, and `formats.rs` notices one that was forgotten.

use colossal_core::Row;
use serde::{Serialize, de::DeserializeOwned};

use crate::{Error, Result};

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Record = 1,
    Row = 2,
    /// A part of a copy of the state.
    Piece = 3,
}

/// How the content has to be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    Plain = 0,
    Packed = 1,
}

const VERSION: u8 = 1;

/// Appends an envelope with what `content` writes.
pub(crate) fn wrap(kind: Kind, out: &mut Vec<u8>, content: impl FnOnce(&mut Vec<u8>)) {
    wrap_as(Form::Plain, kind, out, content);
}

pub(crate) fn wrap_as(
    form: Form,
    kind: Kind,
    out: &mut Vec<u8>,
    content: impl FnOnce(&mut Vec<u8>),
) {
    let start = out.len();
    out.extend([0; 4]);
    out.extend([kind as u8, VERSION]);
    out.extend((form as u16).to_le_bytes());
    content(out);
    let checksum = crc32fast::hash(&out[start + 4..]);
    out[start..start + 4].copy_from_slice(&checksum.to_le_bytes());
}

/// The content of an envelope, if it is whole, of this kind, and not packed.
pub(crate) fn unwrap(kind: Kind, bytes: &[u8]) -> Result<&[u8]> {
    match unwrap_any(kind, bytes)? {
        (Form::Plain, content) => Ok(content),
        (Form::Packed, _) => Err(unknown("flags", Form::Packed as u16)),
    }
}

/// The content of an envelope and its form, if it is whole and of this kind.
pub(crate) fn unwrap_any(kind: Kind, bytes: &[u8]) -> Result<(Form, &[u8])> {
    const DAMAGED: Error = Error::Damaged("envelope");
    let (checksum, rest) = bytes.split_first_chunk().ok_or(DAMAGED)?;
    if u32::from_le_bytes(*checksum) != crc32fast::hash(rest) {
        return Err(DAMAGED);
    }
    let (&[found, version, low, high], content) = rest.split_first_chunk().ok_or(DAMAGED)?;
    if found != kind as u8 {
        return Err(unknown("kind", found.into()));
    }
    if version != VERSION {
        return Err(unknown("version", version.into()));
    }
    match u16::from_le_bytes([low, high]) {
        0 => Ok((Form::Plain, content)),
        1 => Ok((Form::Packed, content)),
        flags => Err(unknown("flags", flags)),
    }
}

fn unknown(what: &'static str, number: u16) -> Error {
    Error::Unknown { what, number }
}

pub(crate) fn put(content: &impl Serialize, out: &mut Vec<u8>) {
    let bytes = std::mem::take(out);
    *out = postcard::to_extend(content, bytes).expect("a Vec takes everything");
}

/// Reads all of `bytes`. A length that they claim gets at most a megabyte before its content is read.
pub(crate) fn read<T: DeserializeOwned>(bytes: &[u8], what: &'static str) -> Result<T> {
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
