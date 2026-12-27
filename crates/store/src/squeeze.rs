//! Making bytes smaller with zstd, against others that whoever unpacks them has too.

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};
use twox_hash::XxHash3_64;
use zstd_safe::{CCtx, CParameter, DCtx, ErrorCode, compress_bound};

use crate::{Error, Result};

/// The lengths that are squeezed. Below that it saves next to nothing, and the core's longest record,
/// with a program, has half of the most.
pub(crate) const LENGTHS: RangeInclusive<usize> = 128..=32 << 20;

/// The fastest that isn't made for speed alone. Higher ones save 5 to 10% of a request and take two
/// to four times as long.
const LEVEL: i32 = 1;

/// The logarithms of how far back zstd may look, and of the most places that it notes.
const WINDOW: (u32, u32) = (10, 27);
const PLACES: (u32, u32) = (12, 20);

/// What shows whether the same bytes come out again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Original {
    length: u32,
    /// Of the base and of the bytes themselves.
    hash: [u8; 8],
}

impl Original {
    fn of(plain: &[u8], base: &[u8]) -> Option<Self> {
        let hash = XxHash3_64::oneshot_with_seed(XxHash3_64::oneshot(base), plain);
        Some(Self {
            length: u32::try_from(plain.len()).ok()?,
            hash: hash.to_le_bytes(),
        })
    }
}

pub(crate) struct Squeezed {
    pub(crate) original: Original,
    pub(crate) bytes: Vec<u8>,
}

/// `None` if the bytes had better stay as they are.
pub(crate) fn squeeze(plain: &[u8], base: &[u8]) -> Option<Squeezed> {
    if !LENGTHS.contains(&plain.len()) {
        return None;
    }
    let bytes = compress(plain, base).ok()?;
    let original = Original::of(plain, base)?;
    (bytes.len() < plain.len()).then_some(Squeezed { original, bytes })
}

fn compress(plain: &[u8], base: &[u8]) -> Result<Vec<u8>, ErrorCode> {
    let window = (plain.len() + base.len()).next_power_of_two().ilog2();
    let window = window.clamp(WINDOW.0, WINDOW.1);
    // On its own zstd would forget where a long base begins, and find nothing of it.
    let places = (window - 2).clamp(PLACES.0, PLACES.1);
    let mut context = CCtx::create();
    context.set_parameter(CParameter::CompressionLevel(LEVEL))?;
    context.set_parameter(CParameter::WindowLog(window))?;
    context.set_parameter(CParameter::HashLog(places))?;
    context.set_parameter(CParameter::ContentSizeFlag(false))?;
    context.ref_prefix(base)?;
    let mut packed = Vec::with_capacity(compress_bound(plain.len()));
    context.compress2(&mut packed, plain)?;
    Ok(packed)
}

/// Undoes [`squeeze`], whose `base` has to be the same.
pub(crate) fn unsqueeze(bytes: &[u8], base: &[u8], original: Original) -> Result<Vec<u8>> {
    const DAMAGED: Error = Error::Damaged("packed bytes, or what they were packed against");
    let length = usize::try_from(original.length).map_err(|_| DAMAGED)?;
    if !LENGTHS.contains(&length) {
        return Err(DAMAGED);
    }
    let mut context = DCtx::create();
    context.ref_prefix(base).map_err(|_| DAMAGED)?;
    // It writes no more than there is room for.
    let mut plain = Vec::with_capacity(length);
    context.decompress(&mut plain, bytes).map_err(|_| DAMAGED)?;
    if Original::of(&plain, base) == Some(original) {
        Ok(plain)
    } else {
        Err(DAMAGED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes in which nothing repeats.
    fn noise(length: usize) -> Vec<u8> {
        let mut state = 1_u64;
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            u8::try_from(state >> 56).unwrap()
        };
        (0..length).map(|_| next()).collect()
    }

    #[test]
    fn a_long_text_shrinks_to_what_is_new_in_it() {
        for length in [10_000, 200_000, 5_000_000] {
            let old = noise(length);
            let new = [&old[..length / 2], b"something new", &old[length / 2..]].concat();
            let Squeezed { original, bytes } = squeeze(&new, &old).unwrap();
            assert!(bytes.len() < 1_000, "{length}: {}", bytes.len());
            assert_eq!(unsqueeze(&bytes, &old, original).unwrap(), new);
        }
    }

    #[test]
    fn what_does_not_shrink_is_left_alone() {
        assert!(squeeze(&noise(1_000), &[]).is_none());
        assert!(squeeze(&[0; 127], &[]).is_none());
        assert!(squeeze(&vec![0; LENGTHS.end() + 1], &[]).is_none());
    }

    #[test]
    fn bytes_that_unpack_to_more_than_the_limit_are_refused() {
        let plain = vec![0; LENGTHS.end() + 1];
        let bytes = compress(&plain, &[]).unwrap();
        let original = Original::of(&plain, &[]).unwrap();
        assert!(unsqueeze(&bytes, &[], original).is_err());
    }

    #[test]
    fn nothing_else_than_what_went_in_comes_out() {
        let Squeezed { original, bytes } = squeeze(&[0; 1_000], &[]).unwrap();
        for length in [0, 999, 1_001, u32::MAX] {
            let original = Original { length, ..original };
            assert!(unsqueeze(&bytes, &[], original).is_err(), "{length}");
        }
        let other = squeeze(&[1; 1_000], &[]).unwrap();
        assert!(unsqueeze(&other.bytes, &[], original).is_err());
        assert!(unsqueeze(&bytes, b"another base", original).is_err());
    }
}
