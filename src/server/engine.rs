//! The engine that agents' programs run in. It is compiled at the first start of a release and kept
//! with its hash, since that takes longer than everything else at a start.

use std::fs::{self, File};
use std::io;
use std::os::fd::AsFd as _;
use std::path::{Path, PathBuf};
use std::slice;
use std::thread::Builder;

use colossal_core::{Digest, Seed, Time};
use colossal_loader::Code;
use colossal_worker::{
    Compiled, Input, Machine, Outside, Start, THREAD_STACK, compile, compiler, digest,
};

/// The engine as a release ships it.
#[derive(Clone, Debug)]
pub struct Engine {
    /// `engine.wasm`, as `engine/README.md` describes it.
    pub module: PathBuf,
    /// `adapter.js`, which is loaded before any program.
    pub adapter: PathBuf,
    pub probe: Probe,
}

/// A small program of our own. A machine on which it comes to something else is sick.
#[derive(Clone, Debug)]
pub struct Probe {
    pub text: String,
    /// What it comes to when it hears [`EVENT`].
    pub outcome: String,
}

/// The first message to an agent that has no state.
const EVENT: &str = r#"{"left":{},"turn":{"number":1,"values":{},"lists":{},"complete":true},"message":{"from":{"caller":""},"body":[1,2,3]}}"#;

/// The engine, ready for workers.
pub(super) struct Opened {
    pub(super) code: Code,
    /// The start that has loaded nothing.
    pub(super) blank: Start,
    /// The hash of `engine.wasm`.
    pub(super) hash: Digest,
    pub(super) adapter: String,
    pub(super) probe: Start,
    /// What the probe is given, and the hash of what it has to come to.
    pub(super) input: Input,
    pub(super) digest: Digest,
}

/// What is kept in a folder of its own. The hashes are written last, so whatever doesn't fit them is
/// made again.
struct Kept(PathBuf);

/// The hashes of what the files were made of and of the files themselves.
type Hashes = [Digest; 4];

impl Probe {
    /// For the engine that comes with Colossal.
    pub fn new() -> Self {
        Self {
            text: r#"process.getBuiltinModule("colossal").agent((numbers) => numbers.map((it) => it * 2));"#.to_owned(),
            outcome: r#"{"status":"done","result":[2,4,6],"effects":[]}"#.to_owned(),
        }
    }
}

impl Default for Probe {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    /// `folder` belongs to this alone.
    pub(super) fn open(&self, folder: PathBuf) -> io::Result<Opened> {
        let module = fs::read(&self.module)?;
        let adapter = fs::read_to_string(&self.adapter)?;
        let hash = Digest::of(&module);
        let compiler = compiler().map_err(io::Error::other)?.to_le_bytes();
        let parts = [
            &compiler,
            &hash.0[..],
            adapter.as_bytes(),
            self.probe.text.as_bytes(),
        ];
        let source = parts.map(|part| Digest::of(part).0).concat();
        let source = Digest::of(&source);

        fs::create_dir_all(&folder)?;
        let kept = Kept(folder);
        let opened = kept.open(source).or_else(|_| {
            // Whatever is wrong with the files, they are made again.
            kept.make(source, &module, [&adapter, &self.probe.text])?;
            kept.open(source)
        });
        let (code, blank, probe) = opened?;
        Ok(Opened {
            code,
            blank,
            hash,
            adapter,
            probe,
            input: Input {
                time: Time(0),
                seed: Seed([0; 32]),
                events: vec![EVENT.to_owned()],
            },
            digest: digest(slice::from_ref(&self.probe.outcome)),
        })
    }
}

impl Kept {
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn open(&self, source: Digest) -> io::Result<(Code, Start, Start)> {
        let [made_of, code, blank, probe] = self.hashes()?;
        if made_of != source {
            return Err(io::Error::other("this is another engine's"));
        }
        Ok((
            Code::open(&self.path("code"), code.0)?,
            open_start(&self.path("blank"), blank)?,
            open_start(&self.path("probe"), probe)?,
        ))
    }

    fn hashes(&self) -> io::Result<Hashes> {
        let bytes = fs::read(self.path("hashes"))?;
        let hashes: Vec<_> = bytes.as_chunks().0.iter().copied().map(Digest).collect();
        let hashes = hashes.try_into();
        hashes.map_err(|_| io::Error::other("these are no hashes"))
    }

    fn make(&self, source: Digest, module: &[u8], scripts: [&str; 2]) -> io::Result<()> {
        let Compiled { code, blank } = compile(module).map_err(io::Error::other)?;
        self.write("code", &code)?;
        self.write("blank", &blank)?;
        let load = Load {
            code: Code::open(&self.path("code"), Digest::of(&code).0)?,
            blank: File::open(self.path("blank"))?,
            scripts: scripts.map(str::to_owned),
        };
        let probe = load.run()?;
        self.write("probe", &probe)?;
        let hashes: Hashes = [
            source,
            Digest::of(&code),
            Digest::of(&blank),
            Digest::of(&probe),
        ];
        self.write("hashes", &hashes.map(|Digest(hash)| hash).concat())
    }

    /// Never writes into a file that an earlier process may still have mapped.
    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let new = self.path("new");
        fs::write(&new, bytes)?;
        fs::rename(new, self.path(name))
    }
}

fn open_start(path: &Path, hash: Digest) -> io::Result<Start> {
    if Digest::of(&fs::read(path)?) != hash {
        return Err(io::Error::other("this start is damaged"));
    }
    Ok(Start::new(File::open(path)?, hash))
}

/// Makes the probe's start. It is our own code, so it may run in this process.
struct Load {
    code: Code,
    blank: File,
    scripts: [String; 2],
}

struct Nothing;

impl Outside for Nothing {
    fn read(&mut self, _: &str) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn log(&mut self, _: &str) -> io::Result<()> {
        Ok(())
    }
}

impl Load {
    fn run(self) -> io::Result<Vec<u8>> {
        let load = move || {
            let machine = Machine::new(self.code).map_err(io::Error::other)?;
            let start = colossal_loader::Start::open(self.blank.as_fd())?;
            let program = machine.start(start, 256 << 20, Nothing);
            let mut program = program.map_err(io::Error::other)?;
            program.load(&self.scripts).map_err(io::Error::other)?;
            Ok(program.memory().to_vec())
        };
        let thread = Builder::new().stack_size(THREAD_STACK).spawn(load)?;
        let loaded = thread.join();
        loaded.unwrap_or_else(|_| Err(io::Error::other("the engine's probe panics")))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt as _;

    use tempfile::TempDir;

    use super::*;

    const MODULE: &str = include_str!("../../crates/steps/tests/steps/engine.wat");

    fn engine(root: &TempDir, adapter: &str) -> Engine {
        let [module, path] = ["engine.wasm", "adapter.js"].map(|name| root.path().join(name));
        fs::write(&module, wat::parse_str(MODULE).unwrap()).unwrap();
        fs::write(&path, adapter).unwrap();
        Engine {
            module,
            adapter: path,
            probe: Probe::new(),
        }
    }

    #[test]
    #[ignore = "needs the engine to be built"]
    fn the_probe_comes_to_what_it_says() {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("engine/target");
        let root = tempfile::tempdir().unwrap();
        let engine = Engine {
            module: target.join("engine.wasm"),
            adapter: target.join("adapter.js"),
            probe: Probe::new(),
        };
        let folder = root.path().join("engine");
        let opened = engine.open(folder.clone()).unwrap();
        let run = move || {
            let probe = File::open(folder.join("probe")).unwrap();
            let start = colossal_loader::Start::open(probe.as_fd()).unwrap();
            let machine = Machine::new(opened.code).unwrap();
            let mut program = machine.start(start, 16 << 20, Nothing).unwrap();
            program.step(&opened.input).unwrap()
        };
        let thread = Builder::new().stack_size(THREAD_STACK).spawn(run);
        assert_eq!(thread.unwrap().join().unwrap(), [engine.probe.outcome]);
    }

    #[test]
    fn an_engine_is_compiled_once_and_again_if_it_is_damaged_or_another() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("engine");
        // A file that is written again is another one.
        let open = |adapter| {
            engine(&root, adapter).open(folder.clone()).unwrap();
            let files = ["code", "blank", "probe"].map(|name| folder.join(name));
            files.map(|file| fs::metadata(file).unwrap().ino())
        };
        let first = open("an adapter");
        assert_eq!(open("an adapter"), first);
        for damaged in ["code", "blank", "probe", "hashes"] {
            let before = open("an adapter");
            let path = folder.join(damaged);
            let mut bytes = fs::read(&path).unwrap();
            bytes[40] ^= 1;
            fs::write(&path, bytes).unwrap();
            assert_ne!(open("an adapter"), before, "{damaged}");
        }
        let before = open("an adapter");
        assert_ne!(open("another"), before);
    }
}
