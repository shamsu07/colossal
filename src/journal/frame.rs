//! How a frame lies in the journal and its archive: a checksum of the length, a checksum of the
//! length and the body, the length, and the body.
//!
//! Existing files hold this layout, so changing it takes a new `FORMAT`. A reader must tell a last
//! frame that a crash cut short, which is dropped, from damage, which is an error.

use std::io;

use crate::{Error, Result};

pub(super) fn push_frame(out: &mut Vec<u8>, body: &[u8]) {
    encode_frame(out, body.len(), |out| out.extend_from_slice(body));
}

/// Encode directly into the batch, then checksum the contiguous length and body.
pub(super) fn encode_frame(out: &mut Vec<u8>, size: usize, encode: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.reserve(16 + size);
    out.extend([0; 16]);
    encode(out);
    let frame = &mut out[start..];
    debug_assert_eq!(frame.len(), 16 + size);
    let len = (size as u64).to_le_bytes();
    frame[..4].copy_from_slice(&crc32fast::hash(&len).to_le_bytes());
    frame[8..16].copy_from_slice(&len);
    let crc = crc32fast::hash(&frame[8..]);
    frame[4..8].copy_from_slice(&crc.to_le_bytes());
}

/// A length damaged in the middle must never be mistaken for an unfinished last frame.
pub(super) fn next_frame<'a>(rest: &mut &'a [u8]) -> Result<Option<&'a [u8]>> {
    let Some((header, after_len)) = rest.split_first_chunk::<16>() else {
        return Ok(None);
    };
    let (guard, header) = header.split_first_chunk::<4>().expect("16 byte header");
    let (crc, header) = header.split_first_chunk::<4>().expect("12 bytes remain");
    let len: &[u8; 8] = header.try_into().expect("8 bytes remain");
    if crc32fast::hash(len) != u32::from_le_bytes(*guard) {
        if rest.iter().all(|&byte| byte == 0) {
            return Ok(None);
        }
        return Err(Error::Corrupt(
            "journal: invalid frame length checksum".into(),
        ));
    }
    let size = usize::try_from(u64::from_le_bytes(*len)).map_err(io::Error::other)?;
    let Some(body) = after_len.get(..size) else {
        return Ok(None);
    };
    if checksum(*len, body) != u32::from_le_bytes(*crc) {
        return Err(Error::Corrupt("journal: invalid frame checksum".into()));
    }
    *rest = &after_len[body.len()..];
    Ok(Some(body))
}

pub(super) fn checksum(len: [u8; 8], body: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&len);
    hasher.update(body);
    hasher.finalize()
}
