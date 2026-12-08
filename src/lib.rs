//! A prototype of the Colossal runtime for a single agent.
//!
//! An invocation runs as a sequence of steps, and every step's input and outputs are journaled.
//! The live Wasm instance is only a cache: [`Agent::evict`] drops it, and the next step rebuilds it
//! by replaying the journal on a fresh instance. Replay must reproduce each step's outputs exactly.
//! Writes are staged in the journal and committed to the agent's state when the invocation
//! finishes.

use std::collections::BTreeMap;
use std::mem;

use wasmtime::{
    Caller, Engine, Extern, Instance, Linker, Memory, Module, Result, Store, bail, format_err,
};

/// An agent's durable key-value state.
pub type State = BTreeMap<String, String>;

/// Input tags: the first byte of every input handed to the agent.
const EVENT: u8 = 0;
const RESULT: u8 = 1;

/// Something a step asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Write `value` to `key` when the invocation finishes.
    Put { key: String, value: String },
    /// Make an external call; its result is delivered with [`Agent::resume`].
    Call(Vec<u8>),
}

/// Where an invocation stands after a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The agent waits for the result of an external call.
    Waiting,
    /// The invocation finished, and its writes are committed.
    Done,
}

/// One agent: its code, its committed state, the journal of the invocation in flight, and
/// (unless evicted) a live instance.
pub struct Agent {
    module: Module,
    linker: Linker<Context>,
    state: State,
    journal: Vec<Step>,
    live: Option<Live>,
}

/// A journaled step: the input it consumed and the outputs it produced.
struct Step {
    input: Vec<u8>,
    outputs: Vec<Output>,
}

/// A running instance of the agent's module.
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
}

impl Agent {
    /// Loads an agent from its Wasm module and its current state.
    pub fn new(engine: &Engine, wasm: &[u8], state: State) -> Result<Self> {
        let module = Module::new(engine, wasm)?;
        let mut linker = Linker::new(engine);
        linker.func_wrap("rt", "kv_get", kv_get)?;
        linker.func_wrap("rt", "kv_put", kv_put)?;
        linker.func_wrap("rt", "call", call)?;
        Ok(Self {
            module,
            linker,
            state,
            journal: Vec::new(),
            live: None,
        })
    }

    /// Starts an invocation by handing the agent `event`.
    pub fn start(&mut self, event: &[u8]) -> Result<(Status, Vec<Output>)> {
        self.step(tagged(EVENT, event))
    }

    /// Delivers the result of the external call the agent is waiting for.
    pub fn resume(&mut self, result: &[u8]) -> Result<(Status, Vec<Output>)> {
        self.step(tagged(RESULT, result))
    }

    /// Drops the live instance. The journal holds everything needed to rebuild it.
    pub fn evict(&mut self) {
        self.live = None;
    }

    /// The agent's committed state.
    pub fn state(&self) -> &State {
        &self.state
    }

    /// Runs one step on the live instance, rebuilding it first if it was evicted.
    ///
    /// A step that fails leaves no trace: its instance is dropped and nothing is journaled.
    fn step(&mut self, input: Vec<u8>) -> Result<(Status, Vec<Output>)> {
        let mut live = match self.live.take() {
            Some(live) => live,
            None => self.rebuild()?,
        };
        let (status, outputs) = live.run(&input)?;
        self.journal.push(Step {
            input,
            outputs: outputs.clone(),
        });
        match status {
            Status::Waiting => self.live = Some(live),
            Status::Done => self.commit(),
        }
        Ok((status, outputs))
    }

    /// Creates a fresh instance and replays the journal on it.
    fn rebuild(&self) -> Result<Live> {
        let mut live = Live::new(&self.module, &self.linker, &self.state)?;
        for step in &self.journal {
            let (_, outputs) = live.run(&step.input)?;
            if outputs != step.outputs {
                bail!("replay diverged from the journal");
            }
        }
        Ok(live)
    }

    /// Ends the invocation: applies its staged writes and clears the journal.
    fn commit(&mut self) {
        for step in mem::take(&mut self.journal) {
            for output in step.outputs {
                if let Output::Put { key, value } = output {
                    self.state.insert(key, value);
                }
            }
        }
    }
}

impl Live {
    fn new(module: &Module, linker: &Linker<Context>, state: &State) -> Result<Self> {
        let context = Context {
            state: state.clone(),
            outputs: Vec::new(),
        };
        let mut store = Store::new(module.engine(), context);
        let instance = linker.instantiate(&mut store, module)?;
        Ok(Self { store, instance })
    }

    /// Writes `input` into the agent's buffer, runs one step, and collects its outputs.
    fn run(&mut self, input: &[u8]) -> Result<(Status, Vec<Output>)> {
        let store = &mut self.store;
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
        let status = match step.call(&mut *store, ())? {
            0 => Status::Waiting,
            1 => Status::Done,
            code => bail!("the agent returned unknown status {code}"),
        };
        Ok((status, mem::take(&mut store.data_mut().outputs)))
    }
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

    const GREETER: &[u8] = include_bytes!(env!("GREETER_WASM"));

    fn greeter() -> Agent {
        let state = State::from([("greeting".into(), "Hello".into())]);
        Agent::new(&Engine::default(), GREETER, state).unwrap()
    }

    #[test]
    fn evicted_agent_is_rebuilt_by_replay_and_finishes() {
        let mut agent = greeter();

        let (status, outputs) = agent.start(b"greet").unwrap();
        assert_eq!(status, Status::Waiting);
        assert_eq!(outputs, [Output::Call(b"name".to_vec())]);
        assert!(
            !agent.state().contains_key("message"),
            "writes wait for the end"
        );

        agent.evict();
        let (status, _) = agent.resume(b"world").unwrap();

        assert_eq!(status, Status::Done);
        assert_eq!(agent.state()["message"], "Hello, world");
    }

    #[test]
    fn replay_that_diverges_from_the_journal_is_an_error() {
        let mut agent = greeter();
        agent.start(b"greet").unwrap();
        agent.evict();
        agent.journal[0].outputs.clear();

        assert!(agent.resume(b"world").is_err());
    }
}
