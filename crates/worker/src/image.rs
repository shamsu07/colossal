//! A start: the memory that a program begins with, as a file. It has the parts of the memory that
//! aren't zero, and where they go. The code of customers makes such files, so nothing in them is
//! trusted: only a locked worker reads one.

use std::io;
use std::ops::Range;
use std::os::fd::BorrowedFd;

use rustix::io::pread;

use crate::wire::{Reader, invalid};

/// The most memory that a program may begin with.
pub(crate) const MOST_MEMORY: usize = 256 << 20;
const PAGE: usize = 65536;
/// Zeros are left out in pieces of this size, the system's page.
const PIECE: usize = 4096;
/// The number of pages and of parts, before the parts' places.
const HEAD: usize = 8;
const PLACE: usize = 8;
/// Enough for every second piece of the largest memory.
const MOST_PARTS: usize = 1 << 15;

/// Writes down a memory of at least so many pages.
pub(crate) fn save(memory: &[u8], pages: u32) -> Vec<u8> {
    let parts = used_parts(memory);
    let used = number(memory.len().div_ceil(PAGE));
    let mut image = Vec::new();
    image.extend(pages.max(used).to_le_bytes());
    image.extend(number(parts.len()).to_le_bytes());
    for part in &parts {
        image.extend(number(part.start).to_le_bytes());
        image.extend(number(part.len()).to_le_bytes());
    }
    for part in parts {
        image.extend(&memory[part]);
    }
    image
}

fn number(value: usize) -> u32 {
    u32::try_from(value).expect("a WebAssembly memory has at most 4 GiB")
}

/// The parts of the memory that aren't zero, in whole pieces.
fn used_parts(memory: &[u8]) -> Vec<Range<usize>> {
    let mut parts: Vec<Range<usize>> = Vec::new();
    for (index, piece) in memory.chunks(PIECE).enumerate() {
        if piece.iter().all(|byte| *byte == 0) {
            continue;
        }
        let start = index * PIECE;
        let end = start + piece.len();
        match parts.last_mut() {
            Some(part) if part.end == start => part.end = end,
            _ => parts.push(start..end),
        }
    }
    parts
}

/// A start's file, opened.
pub(crate) struct Image<'a> {
    file: BorrowedFd<'a>,
    pub(crate) pages: u32,
    parts: Vec<Range<usize>>,
}

impl<'a> Image<'a> {
    pub(crate) fn open(file: BorrowedFd<'a>) -> io::Result<Self> {
        let mut head = [0; HEAD];
        read_exact(file, &mut head, 0)?;
        let mut head = Reader(&head);
        let pages = head.u32()?;
        let count = head.length()?;
        if usize::try_from(pages).map_err(io::Error::other)? > MOST_MEMORY / PAGE {
            return Err(invalid("a start of over 256 MB"));
        }
        if count > MOST_PARTS {
            return Err(invalid("a start in too many parts"));
        }
        let mut places = vec![0; count * PLACE];
        read_exact(file, &mut places, HEAD)?;
        let mut places = Reader(&places);
        let mut parts = Vec::with_capacity(count);
        for _ in 0..count {
            let start = places.length()?;
            parts.push(start..start + places.length()?);
        }
        Ok(Self { file, pages, parts })
    }

    /// Fills a new memory, which is zero.
    pub(crate) fn copy_to(&self, memory: &mut [u8]) -> io::Result<()> {
        let mut at = HEAD + self.parts.len() * PLACE;
        for part in &self.parts {
            let room = memory
                .get_mut(part.clone())
                .ok_or_else(|| invalid("a start that is larger than its memory"))?;
            read_exact(self.file, room, at)?;
            at += part.len();
        }
        Ok(())
    }
}

fn read_exact(file: BorrowedFd<'_>, mut room: &mut [u8], mut at: usize) -> io::Result<()> {
    while !room.is_empty() {
        let read = pread(file, &mut *room, at as u64)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        room = &mut room[read..];
        at += read;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::fd::AsFd;

    use super::*;

    fn file(image: &[u8]) -> std::fs::File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(image).unwrap();
        file
    }

    #[test]
    fn a_start_leaves_out_only_zeros() {
        let mut memory = vec![0; PAGE];
        memory[PIECE + 7] = 1;
        memory[2 * PIECE] = 2;
        memory[5 * PIECE + 9] = 3;
        let parts = [PIECE..3 * PIECE, 5 * PIECE..6 * PIECE];
        assert_eq!(used_parts(&memory), parts);

        let file = file(&save(&memory, 3));
        let image = Image::open(file.as_fd()).unwrap();
        assert_eq!(image.pages, 3);
        let mut copy = vec![0; PAGE];
        image.copy_to(&mut copy).unwrap();
        assert_eq!(copy, memory);
    }

    #[test]
    fn a_start_that_lies_about_itself_is_refused() {
        let image = save(&[1; PIECE], 1);
        let cut = file(&image[..image.len() - 1]);
        let cut = Image::open(cut.as_fd()).unwrap();
        assert!(cut.copy_to(&mut vec![0; PAGE]).is_err());

        let mut far = image.clone();
        far[HEAD..HEAD + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let far = file(&far);
        let far = Image::open(far.as_fd()).unwrap();
        assert!(far.copy_to(&mut vec![0; PAGE]).is_err());

        let mut large = image.clone();
        large[..4].copy_from_slice(&number(MOST_MEMORY / PAGE + 1).to_le_bytes());
        assert!(Image::open(file(&large).as_fd()).is_err());

        let mut many = image;
        many[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Image::open(file(&many).as_fd()).is_err());
    }
}
