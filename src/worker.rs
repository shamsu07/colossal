//! Worker processes, which run agents' code apart from the node (L1-D7).
//!
//! A node starts workers from the `colossal-worker` program, up to one per core for each tenant,
//! and sends each one step at a time over its stdin and stdout. It never waits on a worker: it
//! polls their pipes beside its sockets. Before it reads a request, a worker locks itself down: it
//! can open no file and no socket, and its environment is empty. So an agent that breaks out of
//! Wasm holds only its own tenant's code and the inputs it was sent, never the journal, the network
//! or the gateway's credentials.
//!
//! Workers keep no agent state. A step arrives with its agent's state and the invocation's steps
//! so far, which the worker replays on a fresh instance before it runs the new step.
//!
//! Nothing a worker says is trusted. One that dies, takes too long, or answers with something that
//! doesn't decode fails the step it was running, as a trap would, and is replaced. An answer that
//! decodes is checked like any step (see `agent`).

use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};
use std::{fmt, iter, mem, thread};

use rustix::event::{self, PollFd, PollFlags, Timespec};
use rustix::io::Errno;

use crate::agent::{Answer, Job, Output, State, Status, Template, TenantId};
use crate::record::{self, Reader, put_bytes, read_frame, write_frame};
use crate::{Error, Result};

#[cfg(test)]
mod cost;
mod guest;
mod sandbox;

use guest::{Compiled, Input, Live};
pub use sandbox::lock_down;

/// Bounds what a compromised worker can make the node allocate.
const MAX_ANSWER: usize = 64 << 20;

/// How long a worker may take over each step it runs or replays, compiling included. Fuel ends a
/// step long before, so only a worker that has left Wasm, or a stalled machine, takes longer.
/// Budgets stay gas: this only frees a worker's lane from one that has stopped.
const STEP_TIME: Duration = Duration::from_secs(10);

/// A request that sends the worker a template, which later requests name by the order they came.
const LOAD: u8 = 0;
/// A request to run a step, answered with its outcome.
const RUN: u8 = 1;

/// Runs agents' steps beside the caller's loop: a tenant's steps go to up to one worker per core,
/// each running one step at a time, and the rest wait their turn in the order they came.
pub struct Workers {
    program: PathBuf,
    step_time: Duration,
    /// The most workers a tenant has at once.
    lanes: usize,
    running: HashMap<TenantId, Vec<Worker>>,
    /// Steps waiting for a worker of their tenant's.
    queued: VecDeque<Job>,
    answers: Vec<Answer>,
}

struct Worker {
    process: Child,
    requests: ChildStdin,
    answers: ChildStdout,
    /// What the worker has been sent, in order.
    templates: Vec<Template>,
    /// Requests the worker hasn't taken yet.
    unsent: Vec<u8>,
    /// The start of an answer.
    received: Vec<u8>,
    /// The step it runs, which fails unless it answers by the deadline.
    out: Option<(Answer, Instant)>,
}

impl Workers {
    /// Workers run `program`, the `colossal-worker` program.
    pub fn new(program: &Path) -> Self {
        Self {
            program: program.to_path_buf(),
            step_time: STEP_TIME,
            lanes: thread::available_parallelism().map_or(1, NonZeroUsize::get),
            running: HashMap::new(),
            queued: VecDeque::new(),
            answers: Vec::new(),
        }
    }

    /// Runs `job` and waits for its answer, for a caller that runs one step at a time. Fails only
    /// if a worker doesn't start, which is the host's fault rather than the tenant's.
    pub fn run(&mut self, job: Job) -> Result<Answer> {
        let seed = job.seed;
        self.start(job)?;
        loop {
            if let Some(at) = self.answers.iter().position(|answer| answer.seed == seed) {
                return Ok(self.answers.swap_remove(at));
            }
            self.wait()?;
        }
    }

    /// Hands `job` to a worker, or queues it until one is free. Fails as [`Workers::run`] does.
    pub(crate) fn start(&mut self, job: Job) -> Result<()> {
        self.queued.push_back(job);
        self.dispatch()
    }

    pub(crate) fn take_answers(&mut self) -> Vec<Answer> {
        mem::take(&mut self.answers)
    }

    /// The pipes to poll for the steps out to move along.
    pub(crate) fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        self.busy().flat_map(Worker::poll_fds)
    }

    /// When the next step out runs out of time.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let workers = self.running.values().flatten();
        workers
            .filter_map(|worker| Some(worker.out.as_ref()?.1))
            .min()
    }

    /// Moves the steps out along as far as their pipes allow now, and fails those out of time.
    /// Fails as [`Workers::run`] does.
    pub(crate) fn pump(&mut self) -> Result<()> {
        let now = Instant::now();
        for workers in self.running.values_mut() {
            workers.retain_mut(|worker| {
                let Some((answer, deadline)) = worker.out.take() else {
                    return true;
                };
                match worker.exchange() {
                    Ok(Some((status, outputs))) => {
                        self.answers.push(Answer {
                            status,
                            outputs,
                            ..answer
                        });
                        true
                    }
                    Ok(None) if now < deadline => {
                        worker.out = Some((answer, deadline));
                        true
                    }
                    // It may be compromised, so it runs nothing more.
                    Ok(None) | Err(_) => {
                        self.answers.push(answer);
                        false
                    }
                }
            });
        }
        self.dispatch()
    }

    fn busy(&self) -> impl Iterator<Item = &Worker> {
        self.running
            .values()
            .flatten()
            .filter(|worker| worker.out.is_some())
    }

    fn wait(&mut self) -> Result<()> {
        if let Some(deadline) = self.deadline() {
            let left = deadline.saturating_duration_since(Instant::now());
            let left = Timespec::try_from(left).map_err(io::Error::other)?;
            let mut pipes: Vec<_> = self.poll_fds().collect();
            match event::poll(&mut pipes, Some(&left)) {
                Ok(_) | Err(Errno::INTR) => {}
                Err(err) => return Err(io::Error::from(err).into()),
            }
        }
        self.pump()
    }

    fn dispatch(&mut self) -> Result<()> {
        for job in mem::take(&mut self.queued) {
            let workers = self.running.entry(job.tenant).or_default();
            let steps = u32::try_from(job.replay.len() + 1).unwrap_or(u32::MAX);
            let deadline = Instant::now() + self.step_time * steps;
            if let Some(worker) = workers.iter_mut().find(|worker| worker.out.is_none()) {
                worker.send(&job, deadline);
            } else if workers.len() < self.lanes {
                let mut worker = Worker::start(&self.program)?;
                worker.send(&job, deadline);
                workers.push(worker);
            } else {
                self.queued.push_back(job);
            }
        }
        Ok(())
    }
}

impl fmt::Debug for Workers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Workers")
            .field("program", &self.program)
            .field("lanes", &self.lanes)
            .field("busy", &self.busy().count())
            .field("queued", &self.queued.len())
            .finish_non_exhaustive()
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
            unsent: Vec::new(),
            received: Vec::new(),
            out: None,
        };
        // A worker announces itself with an empty answer once it is locked down. Until it reads a
        // request it runs only our code, so it needs no deadline yet.
        if read_frame(&mut worker.answers, 0).is_err() {
            return Err(Error::Io(io::Error::other(format!(
                "worker {} did not start; its stderr says why",
                program.display()
            ))));
        }
        rustix::io::ioctl_fionbio(&worker.requests, true)
            .and_then(|()| rustix::io::ioctl_fionbio(&worker.answers, true))
            .map_err(io::Error::from)?;
        Ok(worker)
    }

    /// Queues `job` for the worker, to be answered by `deadline`.
    fn send(&mut self, job: &Job, deadline: Instant) {
        let loaded = self
            .templates
            .iter()
            .position(|sent| sent.is(&job.template));
        let template = if let Some(template) = loaded {
            template
        } else {
            let mut load = vec![LOAD];
            put_bytes(&mut load, job.template.wasm());
            put_bytes(&mut self.unsent, &load);
            self.templates.push(job.template.clone());
            self.templates.len() - 1
        };
        put_bytes(&mut self.unsent, &encode_run(template, job));
        self.out = Some((job.answer(Status::Failed, Vec::new()), deadline));
    }

    fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        let writing = !self.unsent.is_empty();
        let requests = writing.then(|| PollFd::new(&self.requests, PollFlags::OUT));
        iter::once(PollFd::new(&self.answers, PollFlags::IN)).chain(requests)
    }

    /// Writes what the worker takes now and reads what it has said. The step's outcome once the
    /// worker has answered; an error if it broke the protocol or went away.
    fn exchange(&mut self) -> Result<Option<(Status, Vec<Output>)>> {
        while !self.unsent.is_empty() {
            match self.requests.write(&self.unsent) {
                Ok(written) => {
                    self.unsent.drain(..written);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err.into()),
            }
        }
        let mut buffer = [0; 16 << 10];
        loop {
            match self.answers.read(&mut buffer) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
                Ok(read) => self.received.extend(&buffer[..read]),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err.into()),
            }
            if self.received.len() > 8 + MAX_ANSWER {
                return Err(Error::Corrupt("worker: answer too large".into()));
            }
        }
        let Some((len, answer)) = self.received.split_first_chunk() else {
            return Ok(None);
        };
        let len = usize::try_from(u64::from_le_bytes(*len))
            .ok()
            .filter(|len| *len <= MAX_ANSWER)
            .ok_or_else(|| Error::Corrupt("worker: answer too large".into()))?;
        let outcome = match answer.len().cmp(&len) {
            Ordering::Less => return Ok(None),
            Ordering::Equal => record::decode_outcome(Reader(answer))?,
            Ordering::Greater => return Err(Error::Corrupt("worker: answered twice".into())),
        };
        self.received.clear();
        Ok(Some(outcome))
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

fn encode_run(template: usize, job: &Job) -> Vec<u8> {
    let mut run = vec![RUN];
    run.extend((template as u64).to_le_bytes());
    run.extend((job.state.len() as u64).to_le_bytes());
    for (key, value) in &job.state {
        put_bytes(&mut run, key.as_bytes());
        put_bytes(&mut run, value.as_bytes());
    }
    put_bytes(&mut run, &job.event);
    run.extend((job.replay.len() as u64).to_le_bytes());
    for step in &job.replay {
        let mut encoded = Vec::new();
        record::encode_step(&mut encoded, step);
        put_bytes(&mut run, &encoded);
    }
    record::encode_inputs(&mut run, job.result.as_deref(), job.time, job.seed);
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

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::agent::{AgentId, Step};
    use crate::testing::COUNTER;

    fn job(template: &[u8], event: &[u8], replay: Vec<Step>, result: Option<&[u8]>) -> Job {
        Job {
            agent: AgentId(1),
            tenant: TenantId(1),
            template: Template::new(template),
            state: State::new(),
            event: event.to_vec(),
            replay,
            result: result.map(<[u8]>::to_vec),
            time: 0,
            seed: [0; 32],
        }
    }

    /// Runs the counter's second step, replaying `first`, as a worker would.
    fn resume(first: Step) -> Option<(Status, Vec<Output>)> {
        let job = job(COUNTER, b"increment", vec![first], Some(b"1"));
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

    /// A stand-in for the worker program, which runs `script` after saying it is ready.
    fn fake_worker(dir: &Path, script: &str) -> PathBuf {
        let program = dir.join("worker");
        let ready = r"printf '\000\000\000\000\000\000\000\000'";
        fs::write(&program, format!("#!/bin/sh\n{ready}; {script}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        program
    }

    #[test]
    fn a_worker_that_stops_reading_or_answering_fails_its_step_in_time() {
        // More than a pipe holds, so a worker that doesn't read can't take it.
        let job = || job(&vec![0; 1 << 20], b"", Vec::new(), None);
        let dir = tempfile::tempdir().unwrap();
        for script in ["exec sleep 60", "exec cat >/dev/null"] {
            let mut workers = Workers::new(&fake_worker(dir.path(), script));
            workers.step_time = Duration::from_millis(100);
            let started = Instant::now();
            let answer = workers.run(job()).unwrap();
            assert_eq!(
                (answer.status, answer.outputs),
                (Status::Failed, Vec::new()),
                "{script}"
            );
            assert!(started.elapsed() < Duration::from_secs(5), "{script}");
            assert!(workers.running.values().all(Vec::is_empty), "{script}");
        }
    }

    /// An answer that a step finished, as `printf` takes it.
    fn done() -> String {
        let mut outcome = Vec::new();
        record::encode_outcome(&mut outcome, Status::Done, &[]);
        let mut frame = Vec::new();
        put_bytes(&mut frame, &outcome);
        frame.iter().fold(String::new(), |mut octal, byte| {
            write!(octal, "\\{byte:03o}").unwrap();
            octal
        })
    }

    #[test]
    fn a_worker_that_answers_twice_fails_its_step() {
        let dir = tempfile::tempdir().unwrap();
        let script = format!("printf '{0}{0}'; exec sleep 60", done());
        let mut workers = Workers::new(&fake_worker(dir.path(), &script));
        let answer = workers.run(job(b"", b"", Vec::new(), None)).unwrap();
        assert_eq!(answer.status, Status::Failed);
    }

    #[test]
    fn a_step_that_hangs_holds_up_no_other() {
        let dir = tempfile::tempdir().unwrap();
        // Each worker answers its first step and never another.
        let script = format!("printf '{}'; exec sleep 60", done());
        let mut workers = Workers::new(&fake_worker(dir.path(), &script));
        workers.lanes = 2;
        let step = |seed| Job {
            seed: [seed; 32],
            ..job(b"", b"", Vec::new(), None)
        };

        assert_eq!(workers.run(step(1)).unwrap().status, Status::Done);
        workers.start(step(2)).unwrap();
        assert_eq!(workers.run(step(3)).unwrap().status, Status::Done);
        assert_eq!(
            workers.busy().count(),
            1,
            "the step that hangs is still out"
        );
    }
}
