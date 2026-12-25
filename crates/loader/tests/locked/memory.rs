//! Ways to hold more memory than the limit allows, each of which the kernel counts in its own way
//! or not at all, and to map files that aren't for that.

#![expect(unsafe_code, reason = "there is no safe way to ask for such memory")]

use std::ffi::c_void;
use std::os::fd::BorrowedFd;
use std::ptr;

use rustix::io::Result;
use rustix::mm::{
    MapFlags, MprotectFlags, MremapFlags, ProtFlags, mmap, mmap_anonymous, mprotect, mremap,
};

use crate::MEMORY;

const PAGE: usize = 4096;
const WRITABLE: ProtFlags = ProtFlags::READ.union(ProtFlags::WRITE);

fn map(bytes: usize, access: ProtFlags, flags: MapFlags) -> Result<*mut c_void> {
    // SAFETY: the kernel picks a place that nothing uses.
    unsafe { mmap_anonymous(ptr::null_mut(), bytes, access, flags) }
}

pub(crate) fn shared() -> bool {
    map(2 * MEMORY, WRITABLE, MapFlags::SHARED).is_ok()
}

pub(crate) fn as_a_stack() -> bool {
    let flags = MapFlags::PRIVATE | MapFlags::GROWSDOWN;
    map(2 * MEMORY, WRITABLE, flags).is_ok()
}

/// What is made from a piece of the stack is a stack too, but no longer below the stack's limit.
pub(crate) fn a_longer_stack() -> bool {
    let mut unused = [0_u8; 4 * PAGE];
    let page = ptr::from_mut(&mut unused).cast::<u8>();
    let page = page.wrapping_add(page.align_offset(PAGE)).cast();
    // SAFETY: the page is in the middle of a variable that isn't used again.
    unsafe { mremap(page, PAGE, 2 * MEMORY, MremapFlags::MAYMOVE) }.is_ok()
}

/// Each piece is far below the limit.
pub(crate) fn no_longer_writable() -> bool {
    let piece = MEMORY / 4;
    (0..8).all(|_| {
        map(piece, WRITABLE, MapFlags::PRIVATE).is_ok_and(|start| {
            // SAFETY: nothing else knows this memory.
            unsafe {
                start.write_bytes(1, piece);
                mprotect(start, piece, MprotectFlags::READ).is_ok()
            }
        })
    })
}

/// To read a byte of memory that has never been written to takes none, but for each 2 MiB the
/// kernel makes a page to find it by.
pub(crate) fn far_apart() -> bool {
    let bytes = 1 << 40;
    let flags = MapFlags::PRIVATE | MapFlags::NORESERVE;
    map(bytes, ProtFlags::READ, flags).is_ok_and(|start| {
        (0..2 * MEMORY / PAGE).all(|table| {
            // SAFETY: it is within what was mapped.
            let byte = unsafe { start.cast::<u8>().add(table << 21).read_volatile() };
            byte == 0
        })
    })
}

pub(crate) fn from_file(file: BorrowedFd<'_>, access: ProtFlags) -> bool {
    map(PAGE, WRITABLE, MapFlags::PRIVATE).is_ok_and(|place| {
        let flags = MapFlags::PRIVATE | MapFlags::FIXED;
        // SAFETY: nothing else knows this memory.
        unsafe { mmap(place, PAGE, access, flags, file, 0) }.is_ok()
    })
}
