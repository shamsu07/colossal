//! How a frame lies in the journal and its archive: a checksum of the length, a checksum of the
//! length and the body, the length, and the body.
//!
//! Existing files hold this layout, so changing it takes a new `FORMAT`. A reader must tell the
//! last write that a crash cut short, which is dropped, from damage, which is an error.

use std::io;

use super::MARK;
use crate::{Error, Result};

/// The least that a disk writes whole.
const SECTOR: usize = 512;

/// What the page cache writes whole. Every batch starts on one.
pub(super) const PAGE: usize = 4096;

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

/// The frame that starts a batch of the journal `id`. Of what lies before it, the last `pending`
/// bytes may not have been durable yet when it was written, and the last `gap` hold no frame.
pub(super) fn mark(id: u128, pending: u64, gap: u64) -> Vec<u8> {
    let mut body = vec![MARK];
    body.extend(pending.to_le_bytes());
    body.extend(id.to_le_bytes());
    body.extend(gap.to_le_bytes());
    let mut frame = Vec::new();
    push_frame(&mut frame, &body);
    frame
}

/// What a mark of the journal `id` holds: `pending`, and the bytes of `gap`, which older files
/// lack.
fn read_mark(body: &[u8], id: u128) -> Option<(u64, &[u8])> {
    let (pending, rest) = body.strip_prefix(&[MARK])?.split_first_chunk()?;
    let gap = rest.strip_prefix(&id.to_le_bytes())?;
    Some((u64::from_le_bytes(*pending), gap))
}

/// The batch after the one that ends at `at`. Its mark holds the length of the gap between them, so
/// what the first one lost never passes for a gap.
pub(super) fn after_gap(bytes: &[u8], at: usize, id: u128) -> Option<&[u8]> {
    let start = at.next_multiple_of(PAGE);
    let batch = bytes.get(start..)?;
    let body = next_frame(&mut &*batch).ok()??;
    let (_, gap) = read_mark(body, id)?;
    (gap == ((start - at) as u64).to_le_bytes()).then_some(batch)
}

/// Where what follows the frame that ends at `at` starts. That is the next page if the batch ends
/// there: its last sector is on disk, and holds no more frames.
pub(super) fn next_start(bytes: &[u8], at: usize) -> usize {
    let sector = at - at % SECTOR;
    let page = at.next_multiple_of(PAGE);
    let gap = bytes.get(at..page);
    // A frame starts with the checksum of its length, 4 bytes that aren't all zero.
    if at + 4 <= sector + SECTOR && !is_zero(&bytes[sector..at]) && gap.is_some_and(is_zero) {
        page
    } else {
        at
    }
}

fn is_zero(bytes: &[u8]) -> bool {
    const ZEROS: [u8; 4096] = [0; 4096];
    bytes
        .chunks(ZEROS.len())
        .all(|chunk| *chunk == ZEROS[..chunk.len()])
}

/// Whether what follows the last whole frame, which ends at `at`, is a write that a power cut left
/// unfinished, rather than just zeros. Fails if a power cut can't explain it. A file with no mark
/// before `at` doesn't say what was synced, so a missing sector there is damage.
pub(super) fn is_torn(bytes: &[u8], at: usize, id: u128, marked: bool) -> Result<bool> {
    let tail = &bytes[at..];
    if is_zero(tail) {
        return Ok(false);
    }
    // A mark without its gap, as older files have them.
    let mut frames = tail.windows(16 + 25).enumerate();
    let synced = frames.any(|(offset, frame)| {
        read_mark(&frame[16..], id).is_some_and(|(pending, _)| pending < offset as u64)
    });
    match next_frame(&mut &*tail) {
        Err(err) if !marked || synced || !has_unwritten_sector(bytes, at) => Err(err),
        Ok(_) | Err(_) => Ok(true),
    }
}

/// Whether a sector that the frame at `at` lies in is still zero.
fn has_unwritten_sector(bytes: &[u8], at: usize) -> bool {
    let tail = &bytes[at..];
    let mut size = 16;
    if let Some((guard, rest)) = tail.split_first_chunk::<4>()
        && let Some(len) = rest.get(4..12)
        && crc32fast::hash(len) == u32::from_le_bytes(*guard)
    {
        let len = u64::from_le_bytes(len.try_into().expect("8 bytes"));
        size += usize::try_from(len).unwrap_or(usize::MAX - size);
    }
    let first = SECTOR - at % SECTOR;
    let (head, rest) = tail.split_at(first.min(tail.len()));
    let sectors = size.saturating_sub(first).div_ceil(SECTOR);
    is_zero(head) || rest.chunks(SECTOR).take(sectors).any(is_zero)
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
        if is_zero(rest) {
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
