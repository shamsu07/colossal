//! A running program: the engine's code joined to a memory of its own. Speaks the interface that
//! `engine/README.md` describes.

use colossal_loader::Code;
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use wasmtime_48::{
    Caller, Engine, Extern, Instance, Linker, Memory, MemoryType, Module, Result, Store,
    StoreLimits, StoreLimitsBuilder, TypedFunc, bail, format_err,
};

use crate::engine::config;
use crate::image::Image;
use crate::serve;
use crate::turn::Input;
use crate::wire::{LOG_ROOM, MAX_OUTCOME, log_cost, texts_size};

/// The engine's code, ready to run programs.
pub(crate) struct Machine {
    engine: Engine,
    code: Module,
    linker: Linker<Host>,
}

pub(crate) struct Program {
    store: Store<Host>,
    instance: Instance,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
}

/// What the engine's imports work on.
struct Host {
    limits: StoreLimits,
    time: i64,
    random: ChaCha20Rng,
    /// How much the program may still log.
    log_room: usize,
    /// The last state that was read, if the engine had too little room for it. It asks again.
    unread: Option<(String, String)>,
}

impl Machine {
    pub(crate) fn new(code: Code) -> Result<Self> {
        let mut config = config();
        // It is there if other crates of the same build want it.
        #[cfg(feature = "compiler")]
        config.enable_compiler(false);
        let engine = Engine::new(&config)?;
        let mut linker = Linker::new(&engine);
        linker.func_wrap("rt", "now", |caller: Caller<'_, Host>| caller.data().time)?;
        linker.func_wrap("rt", "random", random)?;
        linker.func_wrap("rt", "read", read)?;
        linker.func_wrap("rt", "log", log)?;
        linker.func_wrap("rt", "fail", fail)?;
        Ok(Self {
            code: code.load(&engine)?,
            engine,
            linker,
        })
    }

    /// A new program that begins with this memory, and may have so many bytes of it.
    pub(crate) fn start(&self, image: &Image<'_>, memory: usize) -> Result<Program> {
        let host = Host {
            limits: StoreLimitsBuilder::new().memory_size(memory).build(),
            time: 0,
            random: ChaCha20Rng::from_seed([0; 32]),
            log_room: 0,
            unread: None,
        };
        let mut store = Store::new(&self.engine, host);
        store.limiter(|host| &mut host.limits);
        let memory = Memory::new(&mut store, MemoryType::new(image.pages, None))?;
        image.copy_to(memory.data_mut(&mut store))?;
        let mut linker = self.linker.clone();
        linker.define(&store, "env", "memory", memory)?;
        let instance = linker.instantiate(&mut store, &self.code)?;
        Ok(Program {
            alloc: instance.get_typed_func(&mut store, "alloc")?,
            store,
            instance,
            memory,
        })
    }
}

impl Program {
    /// From now on the node hears what the program logs.
    pub(crate) fn open_log(&mut self) {
        self.store.data_mut().log_room = LOG_ROOM;
    }

    /// Runs scripts in an engine that has run none. Other steps' time and random numbers are not
    /// theirs: every agent that begins from here sees the same.
    pub(crate) fn load(&mut self, scripts: &[String]) -> Result<()> {
        self.instance
            .get_typed_func::<(), ()>(&mut self.store, "_initialize")?
            .call(&mut self.store, ())?;
        let load = self
            .instance
            .get_typed_func::<(u32, u32), ()>(&mut self.store, "load")?;
        for script in scripts {
            let text = self.put(script)?;
            load.call(&mut self.store, text)?;
        }
        Ok(())
    }

    /// Hands in the events one by one, and returns what each came to.
    pub(crate) fn step(&mut self, input: &Input) -> Result<Vec<String>> {
        let host = self.store.data_mut();
        host.time = i64::try_from(input.time.0)?;
        host.random = ChaCha20Rng::from_seed(input.seed.0);
        let step = self
            .instance
            .get_typed_func::<(u32, u32), u64>(&mut self.store, "step")?;
        let mut outcomes = Vec::new();
        for event in &input.events {
            let text = self.put(event)?;
            let packed = step.call(&mut self.store, text)?;
            let (ptr, len) = (packed >> 32, packed & u64::from(u32::MAX));
            let outcome = part(self.memory.data(&self.store), ptr, len)?;
            outcomes.push(str::from_utf8(outcome)?.to_owned());
            if texts_size(&outcomes) > MAX_OUTCOME {
                bail!("the step asked for more than 16 MB");
            }
        }
        Ok(outcomes)
    }

    pub(crate) fn memory(&self) -> &[u8] {
        self.memory.data(&self.store)
    }

    fn put(&mut self, text: &str) -> Result<(u32, u32)> {
        let len = u32::try_from(text.len())?;
        let ptr = self.alloc.call(&mut self.store, len)?;
        self.memory
            .write(&mut self.store, usize::try_from(ptr)?, text.as_bytes())?;
        Ok((ptr, len))
    }
}

fn random(mut caller: Caller<'_, Host>, ptr: u32, len: u32) -> Result<()> {
    let (data, host) = memory(&mut caller)?.data_and_store_mut(&mut caller);
    host.random.fill_bytes(part_mut(data, ptr, len)?);
    Ok(())
}

/// Returns the length of what was asked for, or -1 if there is none. If the room is too small,
/// nothing is written.
fn read(mut caller: Caller<'_, Host>, ptr: u32, len: u32, out: u32, room: u32) -> Result<i32> {
    let (data, host) = memory(&mut caller)?.data_and_store_mut(&mut caller);
    let what = str::from_utf8(part(data, ptr.into(), len.into())?)?;
    let state = match host.unread.take() {
        Some((asked, state)) if asked == what => state,
        Some(_) | None => match serve::read_state(what)? {
            Some(state) => state,
            None => return Ok(-1),
        },
    };
    let len = u32::try_from(state.len())?;
    if len <= room {
        part_mut(data, out, len)?.copy_from_slice(state.as_bytes());
    } else {
        host.unread = Some((what.to_owned(), state));
    }
    Ok(i32::try_from(len)?)
}

fn log(mut caller: Caller<'_, Host>, ptr: u32, len: u32) -> Result<()> {
    let (data, host) = memory(&mut caller)?.data_and_store_mut(&mut caller);
    let line = part(data, ptr.into(), len.into())?;
    let line = String::from_utf8_lossy(line);
    match host.log_room.checked_sub(log_cost(&line)) {
        Some(left) => {
            host.log_room = left;
            serve::send_log(line.into_owned())?;
        }
        // Lines after one that was left out would mislead.
        None => host.log_room = 0,
    }
    Ok(())
}

fn fail(mut caller: Caller<'_, Host>, ptr: u32, len: u32) -> Result<()> {
    let data = memory(&mut caller)?.data(&caller);
    let reason = String::from_utf8_lossy(part(data, ptr.into(), len.into())?);
    Err(format_err!("{reason}"))
}

fn memory(caller: &mut Caller<'_, Host>) -> Result<Memory> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| format_err!("the engine exports no memory"))
}

fn part(data: &[u8], ptr: u64, len: u64) -> Result<&[u8]> {
    data.get(usize::try_from(ptr)?..usize::try_from(ptr + len)?)
        .ok_or_else(|| format_err!("the engine named a place outside of its memory"))
}

fn part_mut(data: &mut [u8], ptr: u32, len: u32) -> Result<&mut [u8]> {
    let start = usize::try_from(ptr)?;
    data.get_mut(start..start + usize::try_from(len)?)
        .ok_or_else(|| format_err!("the engine named a place outside of its memory"))
}
