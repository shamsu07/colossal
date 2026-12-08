//! A prototype of the Colossal runtime for a single agent.
//!
//! An invocation runs as a sequence of steps. Every step's input and outputs are appended to the
//! agent's journal file, and synced, before its outputs are released. The journal is the only
//! source of truth: the agent's state is its starting state plus the writes of every finished
//! invocation, and the live Wasm instance is only a cache. [`Agent::evict`] drops the instance,
//! and the next step rebuilds it by replaying the open invocation's steps on a fresh instance.
//! Replay must reproduce each step exactly. A restart works the same way: [`Agent::open`] reads
//! the journal back.

mod journal;

use std::collections::BTreeMap;
use std::mem;
use std::path::Path;

use wasmtime::{
    Caller, Engine, Extern, Instance, Linker, Memory, Module, Result, Store, bail, format_err,
};

use journal::Journal;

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
    /// The agent trapped. The invocation is over, and its writes are discarded.
    Failed,
}

/// One agent: its code, its journal, the state and open invocation read from the journal, and
/// (unless evicted) a live instance.
pub struct Agent {
    module: Module,
    linker: Linker<Context>,
    journal: Journal,
    state: State,
    /// The steps of the open invocation, empty when none is open.
    in_flight: Vec<Step>,
    live: Option<Live>,
}

/// A journaled step: the input it consumed, where it left the invocation, and its outputs.
#[derive(Debug, PartialEq, Eq)]
struct Step {
    input: Vec<u8>,
    status: Status,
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
    /// Opens an agent from its Wasm module and its journal file, which is created if missing.
    /// `genesis` is the agent's state before its first invocation.
    pub fn open(engine: &Engine, wasm: &[u8], journal: &Path, genesis: State) -> Result<Self> {
        let module = Module::new(engine, wasm)?;
        let mut linker = Linker::new(engine);
        linker.func_wrap("rt", "kv_get", kv_get)?;
        linker.func_wrap("rt", "kv_put", kv_put)?;
        linker.func_wrap("rt", "call", call)?;
        let (journal, steps) = Journal::open(journal)?;
        let mut agent = Self {
            module,
            linker,
            journal,
            state: genesis,
            in_flight: Vec::new(),
            live: None,
        };
        for step in steps {
            agent.settle(step);
        }
        Ok(agent)
    }

    /// Starts an invocation by handing the agent `event`.
    pub fn start(&mut self, event: &[u8]) -> Result<(Status, Vec<Output>)> {
        if !self.in_flight.is_empty() {
            bail!("an invocation is already open");
        }
        self.step(tagged(EVENT, event))
    }

    /// Delivers the result of the external call the agent is waiting for.
    pub fn resume(&mut self, result: &[u8]) -> Result<(Status, Vec<Output>)> {
        if self.in_flight.is_empty() {
            bail!("no invocation is waiting for a result");
        }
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

    /// The external call the open invocation is waiting for, if any.
    ///
    /// After a restart the caller cannot know whether the call was made before the crash, so it
    /// makes it again. Until calls carry stable ids, they must be safe to repeat.
    pub fn pending_call(&self) -> Option<&[u8]> {
        self.in_flight
            .last()?
            .outputs
            .iter()
            .find_map(|output| match output {
                Output::Call(request) => Some(request.as_slice()),
                Output::Put { .. } => None,
            })
    }

    /// Runs one step on the live instance, rebuilding it first if it was evicted, and journals the
    /// step before returning its outputs.
    ///
    /// If the agent traps, the step is journaled as [`Status::Failed`]. Any other error is the
    /// host's: nothing is journaled, and the invocation stays where it was.
    fn step(&mut self, input: Vec<u8>) -> Result<(Status, Vec<Output>)> {
        let mut live = match self.live.take() {
            Some(live) => live,
            None => self.rebuild()?,
        };
        let (status, outputs) = live.run(&input).unwrap_or((Status::Failed, Vec::new()));
        let step = Step {
            input,
            status,
            outputs: outputs.clone(),
        };
        self.journal.append(&step)?;
        self.settle(step);
        if status == Status::Waiting {
            self.live = Some(live);
        }
        Ok((status, outputs))
    }

    /// Creates a fresh instance and replays the open invocation on it.
    fn rebuild(&self) -> Result<Live> {
        let mut live = Live::new(&self.module, &self.linker, &self.state)?;
        for step in &self.in_flight {
            let (status, outputs) = live.run(&step.input)?;
            if status != step.status || outputs != step.outputs {
                bail!("replay diverged from the journal");
            }
        }
        Ok(live)
    }

    /// Applies a journaled step: it extends the open invocation, `Done` commits the invocation's
    /// writes, and `Failed` discards them.
    fn settle(&mut self, step: Step) {
        match step.status {
            Status::Waiting => self.in_flight.push(step),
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

    fn greeter(journal: &Path) -> Agent {
        let genesis = State::from([("greeting".into(), "Hello".into())]);
        Agent::open(&Engine::default(), GREETER, journal, genesis).unwrap()
    }

    #[test]
    fn evicted_agent_is_rebuilt_by_replay_and_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let mut agent = greeter(&dir.path().join("journal"));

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
    fn restart_after_any_step_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");

        greeter(&path).start(b"greet").unwrap();
        // The process died; only the journal is left.
        let mut agent = greeter(&path);
        assert_eq!(agent.pending_call(), Some(&b"name"[..]));
        let (status, _) = agent.resume(b"world").unwrap();
        assert_eq!(status, Status::Done);

        let agent = greeter(&path);
        assert_eq!(agent.state()["message"], "Hello, world");
        assert_eq!(agent.pending_call(), None);
    }

    #[test]
    fn trap_fails_the_invocation_and_keeps_the_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        // Without a greeting in its state, the agent panics.
        let open = || Agent::open(&Engine::default(), GREETER, &path, State::new()).unwrap();

        let (status, outputs) = open().start(b"greet").unwrap();
        assert_eq!(status, Status::Failed);
        assert!(outputs.is_empty());

        let mut agent = open();
        assert!(agent.state().is_empty());
        assert_eq!(agent.pending_call(), None);
        assert!(
            agent.start(b"greet").is_ok(),
            "the failed invocation is closed"
        );
    }

    #[test]
    fn replay_that_diverges_from_the_journal_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut agent = greeter(&dir.path().join("journal"));
        agent.start(b"greet").unwrap();
        agent.evict();
        agent.in_flight[0].outputs.clear();

        assert!(agent.resume(b"world").is_err());
    }
}
