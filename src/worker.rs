//! Worker processes, which run agents' code apart from the node (L1-D7).
//!
//! A node starts one worker per tenant from the `colossal-worker` program and sends it one step at
//! a time over its stdin and stdout. Before it reads a request, a worker locks itself down: it can
//! open no file and no socket, and its environment is empty. So an agent that breaks out of Wasm
//! holds only its own tenant's code and the inputs it was sent, never the journal, the network or
//! the gateway's credentials.
//!
//! Workers keep no agent state. A step arrives with its agent's state and the invocation's steps
//! so far, which the worker replays on a fresh instance before it runs the new step.
//!
//! Nothing a worker says is trusted. One that dies, or answers with something that doesn't decode,
//! fails the step it was running, as a trap would, and is replaced. An answer that decodes is
//! checked like any step (see `agent`).

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use crate::agent::{Job, Output, State, Status, Template, TenantId};
use crate::record::{self, Reader, put_bytes};
use crate::{Error, Result};

#[cfg(test)]
mod cost;
mod guest;
mod sandbox;

use guest::{Compiled, Input, Live};
pub use sandbox::lock_down;

/// Bounds what a compromised worker can make the node allocate.
const MAX_ANSWER: u64 = 64 << 20;

/// A request that sends the worker a template, which later requests name by the order they came.
const LOAD: u8 = 0;
/// A request to run a step, answered with its outcome.
const RUN: u8 = 1;

/// One worker per tenant, started when first needed.
pub(crate) struct Workers {
    program: PathBuf,
    running: HashMap<TenantId, Worker>,
}

struct Worker {
    process: Child,
    requests: ChildStdin,
    answers: ChildStdout,
    /// What the worker has been sent, in order.
    templates: Vec<Template>,
}

impl Workers {
    pub(crate) fn new(program: &Path) -> Self {
        Self {
            program: program.to_path_buf(),
            running: HashMap::new(),
        }
    }

    /// Runs `job` in `tenant`'s worker. Fails only if a worker doesn't start, which is the host's
    /// fault rather than the tenant's.
    pub(crate) fn run(&mut self, tenant: TenantId, job: &Job<'_>) -> Result<(Status, Vec<Output>)> {
        let worker = match self.running.entry(tenant) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(Worker::start(&self.program)?),
        };
        if let Ok(outcome) = worker.run(job) {
            return Ok(outcome);
        }
        // It may be compromised, so it runs nothing more.
        self.running.remove(&tenant);
        Ok((Status::Failed, Vec::new()))
    }
}

impl Worker {
    fn start(program: &Path) -> Result<Self> {
        let mut process = Command::new(program)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut worker = Self {
            requests: process.stdin.take().expect("stdin is piped"),
            answers: process.stdout.take().expect("stdout is piped"),
            process,
            templates: Vec::new(),
        };
        // A worker announces itself with an empty answer once it is locked down.
        match read_frame(&mut worker.answers, MAX_ANSWER) {
            Ok(ready) if ready.is_empty() => Ok(worker),
            _ => Err(Error::Io(io::Error::other(format!(
                "worker {} did not start; its stderr says why",
                program.display()
            )))),
        }
    }

    fn run(&mut self, job: &Job<'_>) -> Result<(Status, Vec<Output>)> {
        let loaded = self.templates.iter().position(|sent| sent.is(job.template));
        let template = if let Some(template) = loaded {
            template
        } else {
            let mut load = vec![LOAD];
            put_bytes(&mut load, job.template.wasm());
            write_frame(&mut self.requests, &load)?;
            self.templates.push(job.template.clone());
            self.templates.len() - 1
        };
        write_frame(&mut self.requests, &encode_run(template, job))?;
        let answer = read_frame(&mut self.answers, MAX_ANSWER)?;
        record::decode_outcome(Reader(&answer))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Already gone if it died; nothing more to do either way.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// Runs this process as a worker: locks it down, then runs the steps the node sends on stdin and
/// answers on stdout, until stdin closes.
pub fn serve_worker() -> Result<()> {
    lock_down()?;
    let mut requests = io::stdin().lock();
    let mut answers = io::stdout().lock();
    write_frame(&mut answers, &[])?;
    let mut templates = Vec::new();
    loop {
        let request = match read_frame(&mut requests, u64::MAX) {
            Ok(request) => request,
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        let mut request = Reader(&request);
        match request.byte()? {
            LOAD => templates.push(compile(request.bytes()?)),
            RUN => {
                let (status, outputs) =
                    run(&templates, request)?.unwrap_or((Status::Failed, Vec::new()));
                let mut answer = Vec::new();
                record::encode_outcome(&mut answer, status, &outputs);
                write_frame(&mut answers, &answer)?;
            }
            _ => return Err(Error::Corrupt("request: unknown kind".into())),
        }
    }
}

/// `None` if the template doesn't compile, which fails each of its steps.
fn compile(wasm: &[u8]) -> Option<Compiled> {
    Compiled::new(wasm)
        .inspect_err(|err| eprintln!("a template does not compile, so its steps fail: {err:#}"))
        .ok()
}

fn encode_run(template: usize, job: &Job<'_>) -> Vec<u8> {
    let mut run = vec![RUN];
    run.extend((template as u64).to_le_bytes());
    run.extend((job.state.len() as u64).to_le_bytes());
    for (key, value) in job.state {
        put_bytes(&mut run, key.as_bytes());
        put_bytes(&mut run, value.as_bytes());
    }
    put_bytes(&mut run, job.event);
    run.extend((job.replay.len() as u64).to_le_bytes());
    for step in job.replay {
        let mut encoded = Vec::new();
        record::encode_step(&mut encoded, step);
        put_bytes(&mut run, &encoded);
    }
    record::encode_inputs(&mut run, job.result, job.time, job.seed);
    run
}

/// Runs the step `request` describes. `None` if its template didn't compile, the agent trapped, or
/// the replay did not match the journal: each fails the step.
fn run(
    templates: &[Option<Compiled>],
    mut request: Reader<'_>,
) -> Result<Option<(Status, Vec<Output>)>> {
    let template = usize::try_from(request.u64()?)
        .ok()
        .and_then(|template| templates.get(template))
        .ok_or_else(|| Error::Corrupt("request: unknown template".into()))?;
    let mut state = State::new();
    for _ in 0..request.u64()? {
        state.insert(request.string()?, request.string()?);
    }
    let event = request.bytes()?;
    let mut replay = Vec::new();
    for _ in 0..request.u64()? {
        replay.push(record::decode_step(Reader(request.bytes()?))?);
    }
    let (result, time, seed) = record::decode_inputs(&mut request)?;

    let Some(compiled) = template else {
        return Ok(None);
    };
    let Ok(mut live) = Live::new(compiled, &state) else {
        return Ok(None);
    };
    for step in &replay {
        let outcome = live.run(input(event, step.result.as_deref()), step.time, step.seed);
        if !outcome.is_ok_and(|(status, outputs)| status == step.status && outputs == step.outputs)
        {
            return Ok(None);
        }
    }
    Ok(live.run(input(event, result.as_deref()), time, seed).ok())
}

fn input<'a>(event: &'a [u8], result: Option<&'a [u8]>) -> Input<'a> {
    match result {
        Some(result) => Input::Result(result),
        None => Input::Event(event),
    }
}

/// In one write, so the reader wakes once.
fn write_frame(output: &mut impl Write, frame: &[u8]) -> io::Result<()> {
    let mut framed = Vec::with_capacity(8 + frame.len());
    put_bytes(&mut framed, frame);
    output.write_all(&framed)?;
    output.flush()
}

fn read_frame(input: &mut impl Read, max: u64) -> io::Result<Vec<u8>> {
    let mut len = [0; 8];
    input.read_exact(&mut len)?;
    let len = u64::from_le_bytes(len);
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a frame of {len} bytes"),
        ));
    }
    let mut frame = vec![0; usize::try_from(len).map_err(io::Error::other)?];
    input.read_exact(&mut frame)?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Step;
    use crate::testing::COUNTER;

    /// Runs the counter's second step, replaying `first`, as a worker would.
    fn resume(first: Step) -> Option<(Status, Vec<Output>)> {
        let template = Template::new(COUNTER);
        let job = Job {
            template: &template,
            state: &State::new(),
            event: b"increment",
            replay: &[first],
            result: Some(b"1"),
            time: 0,
            seed: [0; 32],
        };
        let request = encode_run(0, &job);
        let templates = [Some(Compiled::new(COUNTER).unwrap())];
        run(&templates, Reader(&request[1..])).unwrap()
    }

    fn first_step(request: &[u8]) -> Step {
        Step {
            result: None,
            time: 0,
            seed: [0; 32],
            status: Status::Waiting,
            outputs: vec![Output::Call(request.to_vec())],
        }
    }

    #[test]
    fn a_step_runs_after_its_invocation_replays() {
        let put = Output::Put {
            key: "count".into(),
            value: "1".into(),
        };
        assert_eq!(
            resume(first_step(b"amount")),
            Some((Status::Done, vec![put]))
        );
    }

    #[test]
    fn replay_that_diverges_from_the_journal_fails_the_step() {
        assert_eq!(resume(first_step(b"something else")), None);
    }
}
