//! The guest ABI: compiling an agent's Wasm, running a step, and the `rt` host functions.
//!
//! A guest exports `memory`, `agent_buffer(len) -> ptr` and `agent_step() -> status`, where 0 means
//! waiting on the one call the step made and 1 done. Each input is a tag byte (0 event, 1 call
//! result, 2 bounce, 3 failed call) and a payload. A bounce's payload is the handle the message was
//! sent through, as a little-endian `u64`, and then the message. A failed call's is the reason, as
//! text.
//!
//! Only a worker runs this code. Errors here are `wasmtime::Error`, which host functions must
//! return.

use std::mem;

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use wasmtime::{
    Caller, Config, Engine, Extern, Instance, InstanceAllocationStrategy, InstancePre, Linker,
    Memory, Module, PoolingAllocationConfig, Result, Store, StoreLimits, StoreLimitsBuilder, bail,
    format_err,
};

use super::protocol::MAX_ANSWER;
use crate::agent::{Handle, MAX_OUTPUTS, Output, State, Status};

mod wasi;

/// About a tenth of a second of work. Fuel is deterministic, so replay traps where the run did.
const STEP_FUEL: u64 = 100_000_000;
const MAX_MEMORY: usize = 64 << 20;
const MAX_TABLE_ELEMENTS: usize = 64 << 10;
/// Cheaper to clear than to give back to the kernel and fault in again.
const KEEP_RESIDENT: usize = 64 << 10;
/// Reserve the attempt id and status byte before charging for each encoded output.
const OUTPUT_BYTES: usize = MAX_ANSWER - 9;

/// A template, compiled once and shared by every agent that runs it.
pub(super) struct Compiled(InstancePre<Context>);

#[derive(Debug, Clone, Copy)]
pub(super) enum Input<'a> {
    Event(&'a [u8]),
    Result(&'a [u8]),
    Bounced { handle: Handle, message: &'a [u8] },
    Failed(&'a str),
}

pub(super) struct Live {
    pub(super) store: Store<Context>,
    pub(super) instance: Instance,
}

/// What the host functions see during a step.
pub(super) struct Context {
    /// Private to this invocation, including writes from earlier replayed steps.
    state: State,
    outputs: Vec<Output>,
    output_bytes: usize,
    limits: StoreLimits,
    time: i64,
    random: ChaCha20Rng,
    clock_reads: i64,
}

impl Compiled {
    /// At most `instances` can be live at once.
    pub(super) fn new(wasm: &[u8], instances: u32) -> Result<Self> {
        let mut config = Config::new();
        config
            .consume_fuel(true)
            .cranelift_nan_canonicalization(true)
            .wasm_relaxed_simd(false)
            .wasm_multi_memory(false)
            .wasm_memory64(false);
        // Instances take turns in memory that stays mapped. Mapping it anew takes longer than most
        // steps.
        let mut pool = PoolingAllocationConfig::new();
        pool.total_core_instances(instances)
            .total_memories(instances)
            .total_tables(instances)
            .max_core_instance_size(usize::MAX)
            .max_memory_size(MAX_MEMORY)
            .table_elements(MAX_TABLE_ELEMENTS)
            .linear_memory_keep_resident(KEEP_RESIDENT)
            .table_keep_resident(KEEP_RESIDENT);
        config.allocation_strategy(InstanceAllocationStrategy::Pooling(pool));
        let engine = Engine::new(&config)?;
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

impl Live {
    pub(super) fn new(compiled: &Compiled, state: &State) -> Result<Self> {
        let context = Context {
            state: state.clone(),
            outputs: Vec::new(),
            output_bytes: 0,
            limits: StoreLimitsBuilder::new()
                .memory_size(MAX_MEMORY)
                .table_elements(MAX_TABLE_ELEMENTS)
                .memories(1)
                .tables(1)
                .build(),
            time: 0,
            random: ChaCha20Rng::from_seed([0; 32]),
            clock_reads: 0,
        };
        let mut store = Store::new(compiled.0.module().engine(), context);
        store.limiter(|context| &mut context.limits);
        // Start-up, including `_initialize` in WASI reactors such as Go's, gets one step's fuel
        // and sees time 0 and a zero seed, so it too replays exactly.
        store.set_fuel(STEP_FUEL)?;
        let instance = compiled.0.instantiate(&mut store)?;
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
        context.output_bytes = OUTPUT_BYTES;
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
            Input::Bounced { handle, message } => {
                [&[2], &handle.0.to_le_bytes()[..], message].concat()
            }
            Input::Failed(reason) => [&[3], reason.as_bytes()].concat(),
        };
        let ptr = buffer.call(&mut *store, u32::try_from(input.len())?)?;
        memory.write(&mut *store, usize::try_from(ptr)?, &input)?;
        let status = match step.call(&mut *store, ())? {
            0 => Status::Waiting,
            1 => Status::Done,
            code => bail!("the agent returned status {code}"),
        };
        Ok((status, mem::take(&mut store.data_mut().outputs)))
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
    let Some(value) = caller.data().state.get(&key) else {
        return Ok(-1);
    };
    let len = value.len();
    if len > usize::try_from(out_cap)? {
        bail!("the value of `{key}` does not fit the agent's buffer");
    }
    charge(&mut caller, len)?;
    let (data, context) = memory(&mut caller)?.data_and_store_mut(&mut caller);
    let start = usize::try_from(out_ptr)?;
    data.get_mut(start..start + len)
        .ok_or_else(|| format_err!("the agent passed an out-of-bounds range"))?
        .copy_from_slice(context.state[&key].as_bytes());
    Ok(i32::try_from(len)?)
}

fn kv_put(
    mut caller: Caller<'_, Context>,
    key_ptr: u32,
    key_len: u32,
    value_ptr: u32,
    value_len: u32,
) -> Result<()> {
    reserve_output(
        &mut caller,
        17 + usize::try_from(key_len)? + usize::try_from(value_len)?,
    )?;
    let key = read_string(&mut caller, key_ptr, key_len)?;
    let value = read_string(&mut caller, value_ptr, value_len)?;
    let context = caller.data_mut();
    context.state.insert(key.clone(), value.clone());
    context.outputs.push(Output::Put { key, value });
    Ok(())
}

fn call(mut caller: Caller<'_, Context>, ptr: u32, len: u32) -> Result<()> {
    reserve_output(&mut caller, 9 + usize::try_from(len)?)?;
    let request = read(&mut caller, ptr, len)?;
    caller.data_mut().outputs.push(Output::Call(request));
    Ok(())
}

fn send(mut caller: Caller<'_, Context>, handle: u64, ptr: u32, len: u32) -> Result<()> {
    reserve_output(&mut caller, 17 + usize::try_from(len)?)?;
    let message = read(&mut caller, ptr, len)?;
    let to = Handle(handle);
    caller.data_mut().outputs.push(Output::Send { to, message });
    Ok(())
}

fn reserve_output(caller: &mut Caller<'_, Context>, bytes: usize) -> Result<()> {
    let context = caller.data_mut();
    if context.outputs.len() >= MAX_OUTPUTS || context.output_bytes < bytes {
        bail!("step output budget exhausted");
    }
    context.output_bytes -= bytes;
    Ok(())
}

/// Wasmtime meters Wasm instructions, but a single host call can copy megabytes.
fn charge(caller: &mut Caller<'_, Context>, bytes: usize) -> Result<()> {
    let fuel = caller
        .get_fuel()?
        .checked_sub(u64::try_from(bytes)?)
        .ok_or_else(|| format_err!("host byte budget exhausted"))?;
    caller.set_fuel(fuel)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "wasmtime passes the caller by value"
)]
fn now(caller: Caller<'_, Context>) -> i64 {
    caller.data().time
}

fn random(mut caller: Caller<'_, Context>, ptr: u32, len: u32) -> Result<()> {
    charge(&mut caller, usize::try_from(len)?)?;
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
    charge(caller, usize::try_from(len)?)?;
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
