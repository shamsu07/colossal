//! A running program: the engine's code joined to a memory of its own. Speaks the interface that
//! `engine/README.md` describes.

use std::collections::BTreeMap;
use std::{mem, thread};

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use serde::Deserialize;
#[cfg(feature = "wasmtime-48")]
use wasmtime_48 as wasmtime;

use wasmtime::{
    Caller, Config, Extern, Instance, Linker, Memory, Module, Store, StoreLimits,
    StoreLimitsBuilder, TypedFunc, format_err,
};

use crate::Result;
use crate::image;

const MAX_MEMORY: usize = 256 << 20;
/// JavaScript's own limit has to end a deep recursion first, since that one is the same everywhere.
const WASM_STACK: usize = 8 << 20;

/// The engine, compiled once for all programs.
pub(crate) struct Engine {
    wasmtime: wasmtime::Engine,
    code: Module,
    linker: Linker<Host>,
    blank: Vec<u8>,
}

/// A program that has been loaded and waits for its first event. Any number can run from it.
#[derive(Clone)]
pub(crate) struct Start(Module);

pub(crate) struct Program {
    store: Store<Host>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    step: TypedFunc<(u32, u32), u64>,
}

/// An agent's named state, as it was when the turn began.
#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    pub(crate) values: BTreeMap<String, String>,
    pub(crate) lists: BTreeMap<String, Vec<String>>,
}

/// What the engine's imports work on.
struct Host {
    memory: StoreLimits,
    time: i64,
    random: ChaCha20Rng,
    state: State,
    log: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Read {
    Value(String),
    List {
        name: String,
        from: usize,
        to: usize,
    },
}

/// What a step came to, as the adapter wrote it, and what the program logged meanwhile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Output {
    pub(crate) outcome: String,
    pub(crate) log: Vec<String>,
}

/// A step's input: when and with which seed it runs, and the event as the adapter reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Input {
    pub(crate) time: i64,
    pub(crate) seed: u64,
    pub(crate) event: String,
}

impl Engine {
    pub(crate) fn new(wasm: &[u8]) -> Result<Self> {
        let mut config = Config::new();
        config
            .cranelift_nan_canonicalization(true)
            .wasm_relaxed_simd(false)
            .async_stack_size(2 * WASM_STACK)
            .max_wasm_stack(WASM_STACK);
        let wasmtime = wasmtime::Engine::new(&config)?;
        let (code, memory) = image::split(wasm)?;
        let code = Module::new(&wasmtime, code)?;
        let pages = code
            .imports()
            .find_map(|import| Some(import.ty().memory()?.minimum()))
            .ok_or("the engine imports no memory")?;
        let mut linker = Linker::new(&wasmtime);
        linker.func_wrap("rt", "now", |caller: Caller<'_, Host>| caller.data().time)?;
        linker.func_wrap("rt", "random", random)?;
        linker.func_wrap("rt", "read", read)?;
        linker.func_wrap("rt", "log", log)?;
        linker.func_wrap("rt", "fail", fail)?;
        Ok(Self {
            wasmtime,
            code,
            linker,
            blank: image::wrap(&memory, pages)?,
        })
    }

    /// Runs the scripts in a new memory, and keeps it as they leave it.
    pub(crate) fn save(&self, scripts: &[&str]) -> Result<Vec<u8>> {
        let blank = self.start(&self.blank)?;
        let (mut store, instance, memory) = self.instantiate(&blank, State::default())?;
        instance
            .get_typed_func::<(), ()>(&mut store, "_initialize")?
            .call(&mut store, ())?;
        let alloc = instance.get_typed_func::<u32, u32>(&mut store, "alloc")?;
        let load = instance.get_typed_func::<(u32, u32), ()>(&mut store, "load")?;
        for script in scripts {
            let (ptr, len) = put(&mut store, &alloc, memory, script)?;
            load.call(&mut store, (ptr, len)).map_err(cause)?;
        }
        // Between calls the stack is empty, and it lies at the front of the memory.
        let stack = instance
            .get_global(&mut store, "__stack_pointer")
            .and_then(|global| global.get(&mut store).i32())
            .ok_or("the engine doesn't export its stack pointer")?;
        let mut bytes = memory.data(&store).to_vec();
        bytes[..usize::try_from(stack)?].fill(0);
        image::wrap(&bytes, 0)
    }

    pub(crate) fn start(&self, saved: &[u8]) -> Result<Start> {
        Ok(Start(Module::new(&self.wasmtime, saved)?))
    }

    pub(crate) fn run(&self, start: &Start, state: State) -> Result<Program> {
        let (mut store, instance, memory) = self.instantiate(start, state)?;
        Ok(Program {
            alloc: instance.get_typed_func(&mut store, "alloc")?,
            step: instance.get_typed_func(&mut store, "step")?,
            store,
            memory,
        })
    }

    fn instantiate(&self, start: &Start, state: State) -> Result<(Store<Host>, Instance, Memory)> {
        let host = Host {
            memory: StoreLimitsBuilder::new().memory_size(MAX_MEMORY).build(),
            time: 0,
            random: ChaCha20Rng::from_seed([0; 32]),
            state,
            log: Vec::new(),
        };
        let mut store = Store::new(&self.wasmtime, host);
        store.limiter(|host| &mut host.memory);
        let memory = Instance::new(&mut store, &start.0, &[])?
            .get_memory(&mut store, "memory")
            .ok_or("the saved start has no memory")?;
        let mut linker = self.linker.clone();
        linker.define(&store, "env", "memory", memory)?;
        let instance = linker.instantiate(&mut store, &self.code)?;
        Ok((store, instance, memory))
    }
}

impl Program {
    /// Hands in one event.
    pub(crate) fn step(&mut self, input: &Input) -> Result<Output> {
        let host = self.store.data_mut();
        host.time = input.time;
        host.random = ChaCha20Rng::seed_from_u64(input.seed);
        let (ptr, len) = put(&mut self.store, &self.alloc, self.memory, &input.event)?;
        let packed = self.step.call(&mut self.store, (ptr, len)).map_err(cause)?;
        let (ptr, len) = (packed >> 32, packed & u64::from(u32::MAX));
        let bytes = part(self.memory.data(&self.store), ptr, len)?;
        Ok(Output {
            outcome: String::from_utf8(bytes.to_vec())?,
            log: mem::take(&mut self.store.data_mut().log),
        })
    }

    pub(crate) fn memory(&self) -> &[u8] {
        self.memory.data(&self.store)
    }
}

/// A thread that programs can run on. WebAssembly uses its thread's stack, and one that is smaller than what
/// a program may take would let the program end the process.
pub(crate) fn thread() -> thread::Builder {
    thread::Builder::new().stack_size(2 * WASM_STACK)
}

/// What went wrong, without the engine's own functions that were running.
#[expect(
    clippy::needless_pass_by_value,
    reason = "`map_err` passes it by value"
)]
fn cause(error: wasmtime::Error) -> String {
    error.root_cause().to_string()
}

fn put(
    store: &mut Store<Host>,
    alloc: &TypedFunc<u32, u32>,
    memory: Memory,
    text: &str,
) -> Result<(u32, u32)> {
    let len = u32::try_from(text.len())?;
    let ptr = alloc.call(&mut *store, len)?;
    memory.write(store, usize::try_from(ptr)?, text.as_bytes())?;
    Ok((ptr, len))
}

fn random(mut caller: Caller<'_, Host>, ptr: u32, len: u32) -> wasmtime::Result<()> {
    let (data, host) = memory(&mut caller)?.data_and_store_mut(&mut caller);
    host.random.fill_bytes(part_mut(data, ptr, len)?);
    Ok(())
}

/// Returns the length of what was asked for, or -1 if there is none. If the room is too small, nothing
/// is written.
fn read(
    mut caller: Caller<'_, Host>,
    ptr: u32,
    len: u32,
    out: u32,
    room: u32,
) -> wasmtime::Result<i32> {
    let (data, host) = memory(&mut caller)?.data_and_store_mut(&mut caller);
    let found = match serde_json::from_slice(part(data, ptr.into(), len.into())?)? {
        Read::Value(name) => host.state.values.get(&name).cloned(),
        Read::List { name, from, to } => host
            .state
            .lists
            .get(&name)
            .and_then(|items| items.get(from..to))
            .map(|items| format!("[{}]", items.join(","))),
    };
    let Some(text) = found else { return Ok(-1) };
    let len = u32::try_from(text.len())?;
    if len <= room {
        part_mut(data, out, len)?.copy_from_slice(text.as_bytes());
    }
    Ok(i32::try_from(len)?)
}

fn log(mut caller: Caller<'_, Host>, ptr: u32, len: u32) -> wasmtime::Result<()> {
    let (data, host) = memory(&mut caller)?.data_and_store_mut(&mut caller);
    let text = String::from_utf8_lossy(part(data, ptr.into(), len.into())?);
    host.log.push(text.into_owned());
    Ok(())
}

fn fail(mut caller: Caller<'_, Host>, ptr: u32, len: u32) -> wasmtime::Result<()> {
    let data = memory(&mut caller)?.data(&caller);
    let reason = String::from_utf8_lossy(part(data, ptr.into(), len.into())?);
    Err(format_err!("the engine gave up: {reason}"))
}

fn memory(caller: &mut Caller<'_, Host>) -> wasmtime::Result<Memory> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| format_err!("the engine exports no memory"))
}

fn part(data: &[u8], ptr: u64, len: u64) -> wasmtime::Result<&[u8]> {
    data.get(usize::try_from(ptr)?..usize::try_from(ptr + len)?)
        .ok_or_else(|| format_err!("the engine passed an out-of-bounds range"))
}

fn part_mut(data: &mut [u8], ptr: u32, len: u32) -> wasmtime::Result<&mut [u8]> {
    let start = usize::try_from(ptr)?;
    data.get_mut(start..start + usize::try_from(len)?)
        .ok_or_else(|| format_err!("the engine passed an out-of-bounds range"))
}
