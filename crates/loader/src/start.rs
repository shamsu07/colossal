//! The memory that a program begins with. It is a file with just those bytes, and all programs that
//! begin from it share its pages until they write to them.

use std::os::fd::BorrowedFd;
use std::{io, process};

use rustix::fs::fstat;
use rustix::mm::{MapFlags, ProtFlags, mmap};
use wasmtime_48::{AsContextMut, Engine, Memory, MemoryType, Result, ensure};

use crate::Loaded;

/// WebAssembly's, a multiple of any system's.
const PAGE: usize = 65536;

/// A start's file, opened. Only the node can write to it, which it does once: a worker has it open
/// for reading, and can neither open it again nor map it for others to see. The code is a sealed
/// copy in memory instead, but there are many starts, and the system can drop a file's pages when
/// memory gets short.
///
/// A disk may still lose some of it. A program that reads what is gone ends its process, and one
/// that reads something else has only its own memory to spoil.
#[derive(Clone, Copy, Debug)]
pub struct Start<'a> {
    file: BorrowedFd<'a>,
    size: usize,
}

impl<'a> Start<'a> {
    /// Fails if the file isn't the memory of a program, going by its length.
    pub fn open(file: BorrowedFd<'a>) -> io::Result<Self> {
        let size = usize::try_from(fstat(file)?.st_size).map_err(io::Error::other)?;
        if size == 0 || !size.is_multiple_of(PAGE) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a start that isn't whole pages",
            ));
        }
        Ok(Self { file, size })
    }

    /// How many bytes a program begins with.
    pub fn size(&self) -> usize {
        self.size
    }
}

impl Loaded {
    /// A new memory for the engine, in a store of its own kind, that begins as this start does.
    #[expect(unsafe_code, reason = "there is no safe way to map a file")]
    pub fn memory(&self, mut store: impl AsContextMut, start: Start<'_>) -> Result<Memory> {
        ensure!(
            Engine::same(store.as_context().engine(), self.module().engine()),
            "a store of another engine"
        );
        let pages = u32::try_from(start.size / PAGE)?;
        let ty = MemoryType::builder().min(pages.into()).build()?;
        let memory = Memory::new(&mut store, ty)?;
        let place = memory.data_ptr(&store).cast();
        // SAFETY: these are the bytes of the memory that was just made, which nothing refers to yet.
        // They are whole pages that wasmtime mapped for this memory alone, since `Code::load` gave
        // the engine no other kind. What takes their place can be read and written as they could.
        // It goes when wasmtime unmaps the memory. A write to it never reaches the file, and nobody
        // writes to the file, as `Start` says.
        let mapped = unsafe {
            mmap(
                place,
                start.size,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::PRIVATE | MapFlags::FIXED,
                start.file,
                0,
            )
        };
        if mapped.is_err() {
            // The old pages may be gone, and wasmtime would later unmap what has come there since.
            process::abort();
        }
        Ok(memory)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileExt;

    use sha2::{Digest, Sha256};
    use wasmtime_48::{Config, Store};

    use super::*;
    use crate::Code;

    fn loaded() -> Loaded {
        with(Config::new())
    }

    fn with(config: Config) -> Loaded {
        let mut compiler = config.clone();
        let compiler = Engine::new(compiler.signals_based_traps(true)).unwrap();
        let compiled = compiler.precompile_module(b"\0asm\x01\0\0\0").unwrap();
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&compiled).unwrap();
        let hash = Sha256::digest(&compiled).into();
        let code = Code::open(file.path(), hash).unwrap();
        code.load(config).unwrap()
    }

    fn file(bytes: &[u8]) -> File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file
    }

    fn is_all(memory: &[u8], byte: u8) -> bool {
        memory.iter().all(|other| *other == byte)
    }

    #[test]
    fn what_a_program_writes_reaches_neither_the_file_nor_another_program() {
        let loaded = loaded();
        let file = file(&vec![7; 2 * PAGE]);
        let start = Start::open(file.as_fd()).unwrap();
        for _ in 0..3 {
            let mut store = Store::new(loaded.module().engine(), ());
            let other = loaded.memory(&mut store, start).unwrap();
            let memory = loaded.memory(&mut store, start).unwrap();
            assert_eq!(memory.data_size(&store), 2 * PAGE);
            assert!(is_all(memory.data(&store), 7));
            memory.data_mut(&mut store).fill(1);
            assert!(is_all(other.data(&store), 7));
        }
        let mut now = vec![0; 2 * PAGE];
        file.read_exact_at(&mut now, 0).unwrap();
        assert!(is_all(&now, 7));
    }

    #[test]
    fn what_a_program_adds_is_zero() {
        let loaded = loaded();
        let file = file(&vec![7; PAGE]);
        let start = Start::open(file.as_fd()).unwrap();
        // The file goes on, but did not when the start was opened.
        file.write_all_at(&vec![8; PAGE], PAGE as u64).unwrap();
        for _ in 0..3 {
            let mut store = Store::new(loaded.module().engine(), ());
            let memory = loaded.memory(&mut store, start).unwrap();
            memory.grow(&mut store, 2).unwrap();
            let (begins_with, added) = memory.data_mut(&mut store).split_at_mut(PAGE);
            assert!(is_all(begins_with, 7));
            assert!(is_all(added, 0));
            added.fill(9);
        }
    }

    #[test]
    fn a_memory_is_mapped_whatever_the_settings_are() {
        let mut heap = Config::new();
        heap.signals_based_traps(false)
            .memory_guard_size(0)
            .memory_reservation(0)
            .memory_init_cow(false);
        let loaded = with(heap);
        let file = file(&vec![7; PAGE]);
        let start = Start::open(file.as_fd()).unwrap();
        let mut store = Store::new(loaded.module().engine(), ());
        let memory = loaded.memory(&mut store, start).unwrap();
        assert!(is_all(memory.data(&store), 7));
    }

    #[test]
    fn a_file_that_is_no_memory_is_refused() {
        for len in [0, 1, PAGE - 1, PAGE + 1] {
            assert!(Start::open(file(&vec![0; len]).as_fd()).is_err(), "{len}");
        }
    }

    #[test]
    fn a_store_of_another_engine_gets_no_memory() {
        let file = file(&vec![0; PAGE]);
        let start = Start::open(file.as_fd()).unwrap();
        let mut store = Store::<()>::default();
        assert!(loaded().memory(&mut store, start).is_err());
    }
}
