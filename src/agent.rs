//! One agent: its code, its state, its queue of events, and the invocation it has open.
//!
//! An invocation is the steps that handle one event, from the event to `Done` or `Failed`. The
//! agent's live Wasm instance is only a cache. It is dropped when an invocation ends and may be
//! evicted while the agent waits on a call; the next step then rebuilds it by replaying the open
//! invocation's steps on a fresh instance. Replay must reproduce every step exactly, so each step
//! records the time and the random seed it was given, and runs on a fixed fuel budget.

use std::collections::VecDeque;
use std::mem;
use std::time::{SystemTime, UNIX_EPOCH};

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use wasmtime::{
    Caller, Config, Engine, Extern, Instance, InstancePre, Linker, Memory, Module, Result, Store,
    bail, format_err,
};

use crate::journal::{Batch, Record};
use crate::{Call, State};

#[cfg(test)]
mod cost;
mod wasi;

/// Input tags: the first byte of every input handed to the agent.
const EVENT: u8 = 0;
const RESULT: u8 = 1;

/// The fuel each step may burn, about a tenth of a second of work. A step that runs out traps.
/// Fuel is counted the same way on every run, so replay runs out at the same point.
const STEP_FUEL: u64 = 100_000_000;

/// An agent's code, compiled and linked once and shared by every agent that runs it.
#[derive(Clone)]
pub struct Template(InstancePre<Context>);

impl Template {
    pub fn new(wasm: &[u8]) -> Result<Self> {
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

/// Something a step asked for.
#[derive(Debug, PartialEq, Eq)]
pub enum Output {
    /// Write `value` to `key` when the invocation finishes.
    Put { key: String, value: String },
    /// Make an external call; its result is the agent's next input.
    Call(Vec<u8>),
    /// Send `message` to agent `to`, where it arrives as an event.
    Send { to: u64, message: Vec<u8> },
}

/// Where an invocation stands after a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The agent waits on the call it just made.
    Waiting,
    /// The invocation finished, and its writes are committed.
    Done,
    /// The agent trapped. The invocation is over, and its writes are discarded.
    Failed,
}

/// A step: the input it took, where it left the invocation, and its outputs.
#[derive(Debug, PartialEq, Eq)]
pub struct Step {
    /// The call result the step took, or `None` for the step that opened the invocation, which
    /// took its event. The event is journaled once, when it is queued.
    pub result: Option<Vec<u8>>,
    /// When the step took its input, in nanoseconds since the Unix epoch. `rt.now` returns it.
    pub time: i64,
    /// The seed of the step's `rt.random` stream.
    pub seed: [u8; 32],
    pub status: Status,
    pub outputs: Vec<Output>,
}

pub struct Agent {
    id: u64,
    template: Template,
    state: State,
    /// Queued events, oldest first. One invocation is open at a time, and while it is open, the
    /// first event is the one it handles.
    inbox: VecDeque<Vec<u8>>,
    /// The steps of the open invocation, empty when none is open.
    in_flight: Vec<Step>,
    /// The result of the call the agent waits on, delivered but not yet run.
    result: Option<Vec<u8>>,
    live: Option<Live>,
}

/// A running instance of the agent's code.
struct Live {
    store: Store<Context>,
    instance: Instance,
}

/// What the host functions see while a step runs.
struct Context {
    /// The state as of the start of the invocation; its writes are only staged.
    state: State,
    /// The outputs of the current step, in order.
    outputs: Vec<Output>,
    /// The current step's time and random stream.
    time: i64,
    random: ChaCha20Rng,
    /// How often the agent has read a WASI clock during the current step.
    clock_reads: i64,
}

impl Agent {
    /// Creates agent `id` with empty state, then applies its journaled `records`.
    pub fn new(id: u64, template: Template, records: Vec<Record>) -> Self {
        let mut agent = Self {
            id,
            template,
            state: State::new(),
            inbox: VecDeque::new(),
            in_flight: Vec::new(),
            result: None,
            live: None,
        };
        for record in records {
            agent.apply(record);
        }
        agent
    }

    /// Applies a record without running any code: queues an event, or settles a step.
    pub fn apply(&mut self, record: Record) {
        match record {
            Record::Event(event) => self.inbox.push_back(event),
            Record::Step(step) => self.settle(step),
        }
    }

    /// Forgets everything the agent has applied, and starts again from empty state.
    pub fn reset(&mut self) {
        *self = Self::new(self.id, self.template.clone(), Vec::new());
    }

    /// Hands over the result of call `id`, which the agent waits on. It runs at the next
    /// [`Agent::advance`].
    pub fn deliver(&mut self, id: u128, result: &[u8]) -> Result<()> {
        if self.result.is_some() || self.pending_call().is_none_or(|call| call.id != id) {
            bail!("agent {} is not waiting on call {id:032x}", self.id);
        }
        self.result = Some(result.to_vec());
        Ok(())
    }

    /// Runs steps while the agent has input it can take: a delivered result or, between
    /// invocations, the oldest queued event. Each step goes into `batch` before it settles.
    ///
    /// Returns the call the agent made and now waits on, if any, and adds the messages its steps
    /// sent to `messages`, each with its receiver. A sent message stays sent even if the
    /// invocation later fails. If a step fails for a reason other than a trap, it is the host's
    /// fault: the error is returned and nothing goes into the batch.
    pub fn advance(
        &mut self,
        batch: &mut Batch,
        messages: &mut Vec<(u64, Vec<u8>)>,
    ) -> Result<Option<Call>> {
        let mut stepped = false;
        loop {
            let result = match self.result.take() {
                Some(result) => Some(result),
                None if self.in_flight.is_empty() && !self.inbox.is_empty() => None,
                None => return Ok(self.pending_call().filter(|_| stepped)),
            };
            let step = self.step(result)?;
            batch.append_step(self.id, &step);
            for output in &step.outputs {
                if let Output::Send { to, message } = output {
                    messages.push((*to, message.clone()));
                }
            }
            self.settle(step);
            stepped = true;
        }
    }

    /// Drops the live instance. The journal holds everything needed to rebuild it.
    pub fn evict(&mut self) {
        self.live = None;
    }

    /// The agent's committed state.
    pub fn state(&self) -> &State {
        &self.state
    }

    /// The call the open invocation waits on, if any.
    pub fn pending_call(&self) -> Option<Call> {
        let step = self.in_flight.last()?;
        let request = step.outputs.iter().find_map(|output| match output {
            Output::Call(request) => Some(request),
            Output::Put { .. } | Output::Send { .. } => None,
        })?;
        Some(Call {
            agent: self.id,
            id: call_id(step.seed),
            request: request.clone(),
        })
    }

    /// Runs one step, which takes `result` or opens an invocation, on the live instance. It
    /// rebuilds the instance first if it was evicted. A trap makes a `Failed` step.
    fn step(&mut self, result: Option<Vec<u8>>) -> Result<Step> {
        let input = self.input(result.as_deref());
        let mut live = match self.live.take() {
            Some(live) => live,
            None => self.rebuild()?,
        };
        let time = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?;
        let mut seed = [0; 32];
        getrandom::fill(&mut seed)?;
        let (status, outputs) = live
            .run(&input, time, seed)
            .unwrap_or((Status::Failed, Vec::new()));
        if status == Status::Waiting {
            self.live = Some(live);
        }
        Ok(Step {
            result,
            time,
            seed,
            status,
            outputs,
        })
    }

    /// Creates a fresh instance and replays the open invocation on it.
    fn rebuild(&self) -> Result<Live> {
        let mut live = Live::new(&self.template, &self.state)?;
        for step in &self.in_flight {
            let input = self.input(step.result.as_deref());
            let (status, outputs) = live.run(&input, step.time, step.seed)?;
            if status != step.status || outputs != step.outputs {
                bail!("agent {}: replay diverged from the journal", self.id);
            }
        }
        Ok(live)
    }

    /// What a step that takes `result` sees, or one that opens an invocation: the result or the
    /// event, behind its tag.
    fn input(&self, result: Option<&[u8]>) -> Vec<u8> {
        match result {
            Some(result) => tagged(RESULT, result),
            None => tagged(
                EVENT,
                self.inbox.front().expect("an invocation has its event"),
            ),
        }
    }

    /// Applies a journaled step. When the invocation ends, its event leaves the inbox: `Done`
    /// commits the invocation's writes, and `Failed` discards them.
    fn settle(&mut self, step: Step) {
        match step.status {
            Status::Waiting => {
                self.in_flight.push(step);
                return;
            }
            Status::Done => {
                self.in_flight.push(step);
                for output in self.in_flight.drain(..).flat_map(|step| step.outputs) {
                    if let Output::Put { key, value } = output {
                        self.state.insert(key, value);
                    }
                }
            }
            Status::Failed => self.in_flight.clear(),
        }
        self.inbox.pop_front();
    }
}

impl Live {
    fn new(template: &Template, state: &State) -> Result<Self> {
        let context = Context {
            state: state.clone(),
            outputs: Vec::new(),
            time: 0,
            random: ChaCha20Rng::from_seed([0; 32]),
            clock_reads: 0,
        };
        let mut store = Store::new(template.0.module().engine(), context);
        // Instantiating runs the module's start function and, in WASI reactors such as Go's,
        // `_initialize`, which sets up the language runtime. Both share one step's budget, and see
        // time 0 and a zero seed.
        store.set_fuel(STEP_FUEL)?;
        let instance = template.0.instantiate(&mut store)?;
        if let Some(initialize) = instance.get_func(&mut store, "_initialize") {
            initialize.typed::<(), ()>(&store)?.call(&mut store, ())?;
        }
        Ok(Self { store, instance })
    }

    /// Writes `input` into the agent's buffer, runs one step at `time` with the random stream from
    /// `seed`, and collects its outputs.
    fn run(&mut self, input: &[u8], time: i64, seed: [u8; 32]) -> Result<(Status, Vec<Output>)> {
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

        let ptr = buffer.call(&mut *store, u32::try_from(input.len())?)?;
        memory.write(&mut *store, usize::try_from(ptr)?, input)?;
        let code = step.call(&mut *store, ())?;
        let outputs = mem::take(&mut store.data_mut().outputs);
        let calls = outputs
            .iter()
            .filter(|output| matches!(output, Output::Call(_)))
            .count();
        // A waiting agent waits on exactly one call, and a finished one leaves none unanswered.
        let status = match (code, calls) {
            (0, 1) => Status::Waiting,
            (1, 0) => Status::Done,
            _ => bail!("the agent returned status {code} after {calls} calls"),
        };
        Ok((status, outputs))
    }
}

/// The id of the call made by the step with `seed`. It comes from a ChaCha20 stream of the seed
/// that `rt.random` never reads. So it is random, the same after a restart, and not predictable
/// from the agent's own random bytes.
fn call_id(seed: [u8; 32]) -> u128 {
    let mut stream = ChaCha20Rng::from_seed(seed);
    stream.set_stream(1);
    let mut id = [0; 16];
    stream.fill_bytes(&mut id);
    u128::from_le_bytes(id)
}

fn tagged(tag: u8, payload: &[u8]) -> Vec<u8> {
    [&[tag], payload].concat()
}

/// `rt.kv_get`: copies the value of a key into the agent's buffer and returns its length, or -1
/// if the key is unset.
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

/// `rt.kv_put`: stages a write.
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

/// `rt.call`: requests an external call.
fn call(mut caller: Caller<'_, Context>, ptr: u32, len: u32) -> Result<()> {
    let request = read(&mut caller, ptr, len)?;
    caller.data_mut().outputs.push(Output::Call(request));
    Ok(())
}

/// `rt.send`: sends a message to agent `to`.
fn send(mut caller: Caller<'_, Context>, to: u64, ptr: u32, len: u32) -> Result<()> {
    let message = read(&mut caller, ptr, len)?;
    caller.data_mut().outputs.push(Output::Send { to, message });
    Ok(())
}

/// `rt.now`: the step's time, in nanoseconds since the Unix epoch.
fn now(caller: Caller<'_, Context>) -> i64 {
    caller.data().time
}

/// `rt.random`: fills `len` bytes at `ptr` from the step's random stream.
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

/// Copies `len` bytes at `ptr` out of the agent's memory.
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

#[cfg(test)]
mod tests {
    use super::*;

    const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));

    #[test]
    fn replay_that_diverges_from_the_journal_is_an_error() {
        let template = Template::new(COUNTER).unwrap();
        let mut agent = Agent::new(1, template, Vec::new());
        agent.apply(Record::Event(b"increment".to_vec()));
        let mut batch = Batch::default();
        agent.advance(&mut batch, &mut Vec::new()).unwrap();

        agent.evict();
        agent.in_flight[0].outputs = vec![Output::Call(b"something else".to_vec())];
        let call = agent.pending_call().unwrap();
        agent.deliver(call.id, b"1").unwrap();

        assert!(agent.advance(&mut batch, &mut Vec::new()).is_err());
    }
}
