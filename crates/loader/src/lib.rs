//! What a worker maps from files: the engine's compiled code, and the memory that a program begins
//! with. Neither can be done in safe Rust, so this crate holds the only `unsafe` of the workspace.
//!
//! wasmtime runs compiled code as it is, so a file that somebody else wrote could do anything. The
//! node opens it with [`Code::open`], which checks its hash, and hands it to each worker that it
//! starts. A worker doesn't check again: that alone would take longer than a worker may take to
//! start. A [`Start`] is made by a customer's code, but is only ever data.

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use sha2::{Digest, Sha256};
use wasmtime_48::{Config, Engine, Module};

mod start;

pub use start::Start;

/// The engine's compiled code, in a file that had the right hash. On Linux nobody can change it any
/// more: it is a sealed copy in memory, which all workers share.
#[derive(Debug)]
pub struct Code(File);

impl Code {
    /// Fails if the file's SHA-256 isn't `hash`, which has to come from who compiled it.
    pub fn open(path: &Path, hash: [u8; 32]) -> io::Result<Self> {
        let code = std::fs::read(path)?;
        if Sha256::digest(&code)[..] != hash {
            let reason = format!("{} is not the engine it should be", path.display());
            return Err(io::Error::new(io::ErrorKind::InvalidData, reason));
        }
        keep(path, &code).map(Self)
    }

    /// The code that this process was given by the node that started it, and that has it from
    /// [`Code::open`].
    pub fn inherited(file: OwnedFd) -> io::Result<Self> {
        let file = File::from(file);
        if !is_sealed(&file) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "this is not an engine that a node has checked",
            ));
        }
        Ok(Self(file))
    }

    /// To hand on to a worker.
    pub fn file(&self) -> io::Result<OwnedFd> {
        self.0.as_fd().try_clone_to_owned()
    }

    /// Maps the code. Fails if another version of wasmtime compiled it, or for another processor or
    /// with other settings.
    #[expect(unsafe_code, reason = "there is no safe way to load compiled code")]
    pub fn load(self, mut config: Config) -> wasmtime_48::Result<Loaded> {
        // This is the default. Without it, a memory could be on the heap, where `Loaded::memory`
        // would map a file over what isn't the memory's.
        config.signals_based_traps(true);
        let engine = Engine::new(&config)?;
        // SAFETY: the file is what our own compiler wrote. `open` compared its hash, and
        // `inherited` takes it from the process that did. It doesn't change while it is mapped: on
        // Linux it is sealed, and elsewhere, where Colossal is only developed, nothing writes to
        // it.
        unsafe { Module::deserialize_open_file(&engine, self.0) }.map(Loaded)
    }
}

/// The engine's code, mapped, in a wasmtime that maps memories too.
#[derive(Debug)]
pub struct Loaded(Module);

impl Loaded {
    pub fn module(&self) -> &Module {
        &self.0
    }
}

#[cfg(target_os = "linux")]
fn keep(_: &Path, code: &[u8]) -> io::Result<File> {
    use std::io::Write;

    use rustix::fs::{MemfdFlags, fcntl_add_seals, memfd_create};

    let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
    let mut file = File::from(memfd_create("engine", flags)?);
    file.write_all(code)?;
    fcntl_add_seals(&file, SEALS)?;
    Ok(file)
}

/// Neither its bytes nor its length can change, nor can the seals.
#[cfg(target_os = "linux")]
const SEALS: rustix::fs::SealFlags = rustix::fs::SealFlags::WRITE
    .union(rustix::fs::SealFlags::SHRINK)
    .union(rustix::fs::SealFlags::GROW)
    .union(rustix::fs::SealFlags::SEAL);

#[cfg(target_os = "linux")]
fn is_sealed(file: &File) -> bool {
    // Asking a file that can't have seals is an error.
    rustix::fs::fcntl_get_seals(file).is_ok_and(|seals| seals.contains(SEALS))
}

#[cfg(not(target_os = "linux"))]
fn keep(path: &Path, _: &[u8]) -> io::Result<File> {
    File::open(path)
}

#[cfg(not(target_os = "linux"))]
fn is_sealed(_: &File) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn code_with_another_hash_is_not_opened() {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), b"compiled").unwrap();
        let hash = Sha256::digest(b"compiled").into();
        assert!(Code::open(file.path(), hash).is_ok());
        fs::write(file.path(), b"compiler").unwrap();
        assert!(Code::open(file.path(), hash).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn code_stays_as_it_was_checked() {
        use std::os::unix::fs::FileExt;

        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), b"compiled").unwrap();
        assert!(Code::inherited(File::open(file.path()).unwrap().into()).is_err());

        let code = Code::open(file.path(), Sha256::digest(b"compiled").into()).unwrap();
        fs::write(file.path(), b"compiler").unwrap();
        let handed_on = File::from(code.file().unwrap());
        assert!(handed_on.write_at(b"x", 0).is_err());
        assert!(handed_on.set_len(1).is_err());
        let mut bytes = [0; 8];
        handed_on.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(&bytes, b"compiled");
        assert!(Code::inherited(handed_on.into()).is_ok());
    }
}
