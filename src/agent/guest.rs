//! The guest ABI: compiling an agent's Wasm, running a step, and the `rt` host functions.
//!
//! A guest exports `memory`, `agent_buffer(len) -> ptr` and `agent_step() -> status`, where 0 means
//! waiting on a call and 1 done. Each input is a tag byte (0 event, 1 call result) and a payload.
//!
//! Errors here are `wasmtime::Error`, which host functions must return.

use std::{fmt, mem};

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use wasmtime::{
    Caller, Config, Engine, Extern, Instance, InstancePre, Linker, Memory, Module, Result, Store,
    bail, format_err,
};

use super::{Handle, Output, State, Status};

mod wasi;

/// About a tenth of a second of work. Fuel is deterministic, so replay traps where the run did.
const STEP_FUEL: u64 = 100_000_000;

/// An agent's code, compiled once and shared by every agent that runs it.
#[derive(Clone)]
pub struct Template(InstancePre<Context>);

#[derive(Debug, Clone, Copy)]
pub(super) enum Input<'a> {
    Event(&'a [u8]),
    Result(&'a [u8]),
}

pub(super) struct Live {
    pub(super) store: Store<Context>,
    pub(super) instance: Instance,
}

/// What the host functions see during a step.
pub(super) struct Context {
    /// As of the start of the invocation: writes are staged in `outputs`.
    state: State,
    outputs: Vec<Output>,
    time: i64,
    random: ChaCha20Rng,
    clock_reads: i64,
}

impl Template {
    pub fn new(wasm: &[u8]) -> crate::Result<Self> {
        let engine = Engine::new(Config::new().consume_fuel(true))?;
        let module = Module::new(&engine, wasm)?;
        let mut linker = Linker::new(&engine);
        linker.func_wrap("rt", "kv_get", kv_get)?;
        linker.func_wrap("rt", "kv_put", kv_put)?;
        linker.func_wrap("rt", "call", call)?;
        linker.func_wrap("rt", "send", send)?;
        linker.func_wrap("rt", "now", now)?;
        linker.func_wrap("rt", "random", random)?;
        wasi::add_to_linker(&mut linker)?;
        Ok(Self(linker.instantiate_pre(&module)?))
    }
}

impl fmt::Debug for Template {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Template").finish_non_exhaustive()
    }
}

impl Live {
    pub(super) fn new(template: &Template, state: &State) -> Result<Self> {
        let context = Context {
            state: state.clone(),
            outputs: Vec::new(),
            time: 0,
            random: ChaCha20Rng::from_seed([0; 32]),
            clock_reads: 0,
        };
        let mut store = Store::new(template.0.module().engine(), context);
        // Start-up, including `_initialize` in WASI reactors such as Go's, gets one step's fuel
        // and sees time 0 and a zero seed, so it too replays exactly.
        store.set_fuel(STEP_FUEL)?;
        let instance = template.0.instantiate(&mut store)?;
        if let Some(initialize) = instance.get_func(&mut store, "_initialize") {
            initialize.typed::<(), ()>(&store)?.call(&mut store, ())?;
        }
        Ok(Self { store, instance })
    }

    pub(super) fn run(
        &mut self,
        input: Input<'_>,
        time: i64,
        seed: [u8; 32],
    ) -> Result<(Status, Vec<Output>)> {
        let store = &mut self.store;
        store.set_fuel(STEP_FUEL)?;
        let context = store.data_mut();
        context.time = time;
        context.random = ChaCha20Rng::from_seed(seed);
        context.clock_reads = 0;
        let buffer = self
            .instance
            .get_typed_func::<u32, u32>(&mut *store, "agent_buffer")?;
        let step = self
            .instance
            .get_typed_func::<(), i32>(&mut *store, "agent_step")?;
        let memory = self
            .instance
            .get_memory(&mut *store, "memory")
            .ok_or_else(|| format_err!("the agent exports no memory"))?;

        let input = match input {
            Input::Event(event) => [&[0], event].concat(),
            Input::Result(result) => [&[1], result].concat(),
        };
        let ptr = buffer.call(&mut *store, u32::try_from(input.len())?)?;
        memory.write(&mut *store, usize::try_from(ptr)?, &input)?;
        let code = step.call(&mut *store, ())?;
        let outputs = mem::take(&mut store.data_mut().outputs);
        let calls = outputs
            .iter()
            .filter(|output| matches!(output, Output::Call(_)))
            .count();
        let status = match (code, calls) {
            (0, 1) => Status::Waiting,
            (1, 0) => Status::Done,
            _ => bail!("the agent returned status {code} after {calls} calls"),
        };
        Ok((status, outputs))
    }
}

/// Returns the value's length, or -1 if the key is unset.
fn kv_get(
    mut caller: Caller<'_, Context>,
    key_ptr: u32,
    key_len: u32,
    out_ptr: u32,
    out_cap: u32,
) -> Result<i32> {
    let key = read_string(&mut caller, key_ptr, key_len)?;
    let Some(value) = caller.data().state.get(&key).cloned() else {
        return Ok(-1);
    };
    if value.len() > usize::try_from(out_cap)? {
        bail!("the value of `{key}` does not fit the agent's buffer");
    }
    memory(&mut caller)?.write(&mut caller, usize::try_from(out_ptr)?, value.as_bytes())?;
    Ok(i32::try_from(value.len())?)
}

fn kv_put(
    mut caller: Caller<'_, Context>,
    key_ptr: u32,
    key_len: u32,
    value_ptr: u32,
    value_len: u32,
) -> Result<()> {
    let key = read_string(&mut caller, key_ptr, key_len)?;
    let value = read_string(&mut caller, value_ptr, value_len)?;
    caller.data_mut().outputs.push(Output::Put { key, value });
    Ok(())
}

fn call(mut caller: Caller<'_, Context>, ptr: u32, len: u32) -> Result<()> {
    let request = read(&mut caller, ptr, len)?;
    caller.data_mut().outputs.push(Output::Call(request));
    Ok(())
}

fn send(mut caller: Caller<'_, Context>, handle: u64, ptr: u32, len: u32) -> Result<()> {
    let message = read(&mut caller, ptr, len)?;
    let to = Handle(handle);
    caller.data_mut().outputs.push(Output::Send { to, message });
    Ok(())
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "wasmtime passes the caller by value"
)]
fn now(caller: Caller<'_, Context>) -> i64 {
    caller.data().time
}

fn random(mut caller: Caller<'_, Context>, ptr: u32, len: u32) -> Result<()> {
    let start = usize::try_from(ptr)?;
    let end = start + usize::try_from(len)?;
    let (data, context) = memory(&mut caller)?.data_and_store_mut(&mut caller);
    let out = data
        .get_mut(start..end)
        .ok_or_else(|| format_err!("the agent passed an out-of-bounds range"))?;
    context.random.fill_bytes(out);
    Ok(())
}

fn memory(caller: &mut Caller<'_, Context>) -> Result<Memory> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| format_err!("the agent exports no memory"))
}

fn read(caller: &mut Caller<'_, Context>, ptr: u32, len: u32) -> Result<Vec<u8>> {
    let start = usize::try_from(ptr)?;
    let end = start + usize::try_from(len)?;
    let memory = memory(caller)?;
    let bytes = memory
        .data(&*caller)
        .get(start..end)
        .ok_or_else(|| format_err!("the agent passed an out-of-bounds range"))?;
    Ok(bytes.to_vec())
}

fn read_string(caller: &mut Caller<'_, Context>, ptr: u32, len: u32) -> Result<String> {
    Ok(String::from_utf8(read(caller, ptr, len)?)?)
}
