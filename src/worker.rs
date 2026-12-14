//! Worker processes, which run agents' code apart from the node (L1-D7).
//!
//! A node starts workers from the `colossal-worker` program, each for one tenant, and sends each
//! one step at a time over its stdin and stdout, with no more steps out than there are cores.
//! It polls their pipes beside its sockets. A single warm step can get one extra poll before
//! journal sync, requesting at most 50 µs. The OS can wake the node later.
//! Before it reads a request, a worker locks itself down. It
//! can open no file and no socket, and its environment is empty. So an agent that breaks out of
//! Wasm holds only its own tenant's code and the inputs it was sent, never the journal, the network
//! or the gateway's credentials.
//!
//! Workers keep no agent state. A step arrives with its agent's state and the invocation's steps
//! so far, which the worker replays on a fresh instance before it runs the new step.
//!
//! A broken worker is replaced once, using the very same job with a new attempt id. A second
//! failure stops the node without consuming the event. Only a guest failure ends its invocation.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{fmt, mem, thread};

use rustix::event::{self, PollFd, Timespec};
use rustix::io::Errno;

use crate::agent::{Answer, Event, Job, Output, State, Status, Template, TenantId};
use crate::child::Child;
use crate::record::{self, Reader, put_bytes, read_frame, write_frame};
use crate::sandbox::{Sandbox, lock_down};
use crate::{Error, Result};

#[cfg(test)]
mod cost;
mod guest;

use guest::{Compiled, Input, Live};

const MAX_REQUEST: usize = 64 << 20;
const MAX_ANSWER: usize = 8 << 20;
// One running and one queued wave, each with its own copies of state and history.
const MAX_CORES: usize = 16;
const MAX_TEMPLATES: usize = 128;
const MAX_TEMPLATE_BYTES: usize = 32 << 20;
const IDLE_TIME: Duration = Duration::from_secs(30);
const DIVERGED: u8 = 3;

/// How long a worker may take over each step it runs or replays, compiling included. Fuel ends a
/// step long before, so only a worker that has left Wasm, or a stalled machine, takes longer.
/// Budgets stay gas: this only frees a worker's lane from one that has stopped.
const STEP_TIME: Duration = Duration::from_secs(10);

/// A request that sends the worker a template, which later requests name by the order they came.
const LOAD: u8 = 0;
/// A request to run a step, answered with its outcome.
const RUN: u8 = 1;

/// Runs agents' steps beside the caller's loop, one per core at most, in workers of each step's
/// tenant. Each worker runs one step at a time, and the rest wait their turn: the next comes from
/// the tenant that has used the least core time.
pub struct Workers {
    program: PathBuf,
    step_time: Duration,
    /// The most steps that run at once, whoever's they are.
    cores: usize,
    running: HashMap<TenantId, Vec<Worker>>,
    queue: Queue,
    answers: Vec<Answer>,
    /// A retry needs a fresh process. Keep its slot until after the journal sync.
    retry: Vec<Job>,
    attempt: u64,
}

struct Worker {
    child: Child,
    /// What the worker has been sent, in order.
    templates: Vec<Template>,
    out: Option<Out>,
    idle_since: Instant,
}

/// The step a worker runs.
struct Out {
    job: Job,
    attempt: u64,
    retry: bool,
    since: Instant,
    deadline: Instant,
}

/// Steps waiting for a core. The next comes from the tenant that has used the least core time, so
/// a tenant that sends many steps holds up no other, and each tenant's run in the order they came.
//
// L6-D5 asks for deficit round-robin, which needs a step's cost before it runs. A step's cost is
// known only once it answers, so this is start-time fair queuing (Goyal, Vin and Cheng, 1996),
// which charges afterwards and is as fair. Linux's CFS orders tasks the same way, and
// CockroachDB's admission queues order tenants by what they have used.
#[derive(Default)]
struct Queue {
    waiting: BTreeMap<TenantId, VecDeque<Job>>,
    /// The core time each tenant's steps have taken.
    used: HashMap<TenantId, Duration>,
    /// What its tenant had used when the latest step left the queue. A tenant with nothing
    /// waiting starts here when it comes back, so it can't save up time while it is away.
    clock: Duration,
}

impl Workers {
    /// Workers run `program`, the `colossal-worker` program.
    pub fn new(program: &Path) -> Self {
        Self {
            program: program.to_path_buf(),
            step_time: STEP_TIME,
            cores: thread::available_parallelism()
                .map_or(1, NonZeroUsize::get)
                .min(MAX_CORES),
            running: HashMap::new(),
            queue: Queue::default(),
            answers: Vec::new(),
            retry: Vec::new(),
            attempt: 0,
        }
    }

    /// Runs `job` and waits for its answer. A host error or replay divergence leaves the event
    /// pending. A deterministic guest trap yields a failed step.
    pub fn run(&mut self, job: Job) -> Result<Answer> {
        let agent = job.agent;
        let seed = job.seed;
        self.start(job)?;
        loop {
            if let Some(at) = self
                .answers
                .iter()
                .position(|answer| answer.agent == agent && answer.seed == seed)
            {
                return Ok(self.answers.swap_remove(at));
            }
            self.wait()?;
        }
    }

    /// Keep at most one wave of jobs waiting behind the running wave. Until there is room
    /// the runtime can leave the agent's state on disk.
    pub(crate) fn capacity(&self) -> usize {
        (2 * self.cores).saturating_sub(self.occupied())
    }

    fn occupied(&self) -> usize {
        self.busy().count() + self.queue.len() + self.answers.len() + self.retry.len()
    }

    /// Hands `job` to a worker, or queues it until one is free. Fails as [`Workers::run`] does.
    pub(crate) fn start(&mut self, job: Job) -> Result<()> {
        self.enqueue(job)?;
        self.dispatch()
    }

    pub(crate) fn enqueue(&mut self, job: Job) -> Result<()> {
        if self.capacity() == 0 {
            return Err(Error::Busy);
        }
        self.queue.push(job);
        Ok(())
    }

    pub(crate) fn take_answers(&mut self) -> Vec<Answer> {
        mem::take(&mut self.answers)
    }

    /// The pipes to poll for the steps out to move along.
    pub(crate) fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        self.busy().flat_map(|worker| worker.child.poll_fds())
    }

    /// When the next step out runs out of time.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let workers = self.running.values().flatten();
        workers
            .filter_map(|worker| Some(worker.out.as_ref()?.deadline))
            .min()
    }

    /// Advances the pipes without waiting. An overdue worker cannot publish a guest failure.
    pub(crate) fn pump(&mut self) -> Result<()> {
        let now = Instant::now();
        let mut fault = None;
        for (tenant, workers) in &mut self.running {
            workers.retain_mut(|worker| {
                let Some(out) = worker.out.take() else {
                    return now.duration_since(worker.idle_since) < IDLE_TIME;
                };
                let reply = worker.exchange(out.attempt);
                if matches!(reply, Ok(None)) && now < out.deadline {
                    worker.out = Some(out);
                    return true;
                }
                self.queue
                    .charge(*tenant, now.saturating_duration_since(out.since));
                match reply {
                    Ok(Some(Reply::Outcome(status, outputs))) => {
                        self.answers.push(out.job.answer(status, outputs));
                        worker.idle_since = now;
                        return true;
                    }
                    Ok(Some(Reply::Diverged)) => {
                        fault = Some(Error::Diverged(out.job.agent));
                    }
                    Ok(None) | Err(_) if !out.retry => self.retry.push(out.job),
                    Ok(None) | Err(_) => {
                        fault = Some(Error::Worker {
                            agent: out.job.agent,
                            reason: "worker stopped responding or broke the protocol twice",
                        });
                    }
                }
                false
            });
        }
        self.running.retain(|_, workers| !workers.is_empty());
        if let Some(err) = fault {
            return Err(err);
        }
        Ok(())
    }

    fn busy(&self) -> impl Iterator<Item = &Worker> {
        self.running
            .values()
            .flatten()
            .filter(|worker| worker.out.is_some())
    }

    fn wait(&mut self) -> Result<()> {
        if let Some(deadline) = self.deadline() {
            self.poll_until(deadline)?;
        }
        self.pump()?;
        self.dispatch()
    }

    /// Give a lone warm step one chance to finish in its input's journal batch.
    /// A queued job, cold start or retry has no pipe to wait on here.
    pub(crate) fn poll_lone_step(&self, until: Instant) -> Result<()> {
        if let Some(deadline) = self.lone_step_deadline(Instant::now(), until) {
            self.poll_until(deadline)?;
        }
        Ok(())
    }

    fn lone_step_deadline(&self, now: Instant, until: Instant) -> Option<Instant> {
        if self.occupied() != 1 {
            return None;
        }
        let limit = now + Duration::from_micros(50);
        let deadline = self.deadline()?.min(until).min(limit);
        (deadline > now).then_some(deadline)
    }

    fn poll_until(&self, deadline: Instant) -> Result<()> {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return Ok(());
        };
        let left = Timespec::try_from(left).map_err(io::Error::other)?;
        let mut pipes: Vec<_> = self.poll_fds().collect();
        match event::poll(&mut pipes, Some(&left)) {
            Ok(_) | Err(Errno::INTR) => Ok(()),
            Err(err) => Err(io::Error::from(err).into()),
        }
    }

    /// Before a sync, reuse only an idle worker already holding the next
    /// tenant's template. Never bypass a cold tenant to run a warm one.
    pub(crate) fn dispatch_warm(&mut self, until: Instant) -> Result<()> {
        if !self.retry.is_empty() {
            return Ok(());
        }
        let mut busy = self.busy().count();
        while busy < self.cores && Instant::now() < until {
            let Some(job) = self.queue.pop_if(|job| {
                self.running
                    .get(&job.tenant)
                    .and_then(|workers| workers.iter().find(|w| w.out.is_none()))
                    .is_some_and(|worker| worker.templates.iter().any(|t| t.is(&job.template)))
            }) else {
                break;
            };
            self.launch(job, false)?;
            busy += 1;
        }
        Ok(())
    }

    /// Starts waiting steps on the cores that are free. A tenant gets a new worker only when its
    /// others are busy, so it never has more than there are cores.
    pub(crate) fn dispatch(&mut self) -> Result<()> {
        for job in mem::take(&mut self.retry) {
            self.launch(job, true)?;
        }
        let mut busy = self.busy().count();
        while busy < self.cores
            && let Some(job) = self.queue.pop_if(|_| true)
        {
            self.launch(job, false)?;
            busy += 1;
        }
        Ok(())
    }

    fn launch(&mut self, job: Job, retry: bool) -> Result<()> {
        let steps = u32::try_from(job.replay.len() + 1).unwrap_or(u32::MAX);
        let deadline = Instant::now() + self.step_time * steps;
        self.attempt = self.attempt.checked_add(1).ok_or(Error::Worker {
            agent: job.agent,
            reason: "attempt id exhausted",
        })?;
        let tenant = job.tenant;
        let worker = self.running.get_mut(&tenant).and_then(|workers| {
            workers
                .iter_mut()
                .find(|worker| !retry && worker.out.is_none())
        });
        let worker = if let Some(worker) = worker {
            if !worker.fits(&job.template) {
                *worker = Worker::start(&self.program)?;
            }
            worker
        } else {
            self.make_room();
            let workers = self.running.entry(tenant).or_default();
            workers.push(Worker::start(&self.program)?);
            workers.last_mut().expect("a worker was just added")
        };
        worker.send(job, deadline, self.attempt, retry)
    }

    /// A burst across many tenants must not leave a process per tenant.
    fn make_room(&mut self) {
        if self.running.values().map(Vec::len).sum::<usize>() < 2 * self.cores {
            return;
        }
        let oldest = self
            .running
            .iter()
            .flat_map(|(&tenant, workers)| {
                workers
                    .iter()
                    .enumerate()
                    .filter(|(_, worker)| worker.out.is_none())
                    .map(move |(index, worker)| (worker.idle_since, tenant, index))
            })
            .min();
        if let Some((_, tenant, index)) = oldest {
            let workers = self
                .running
                .get_mut(&tenant)
                .expect("a tenant with an idle worker");
            workers.swap_remove(index);
            if workers.is_empty() {
                self.running.remove(&tenant);
            }
        }
    }
}

impl fmt::Debug for Workers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Workers")
            .field("program", &self.program)
            .field("cores", &self.cores)
            .field("busy", &self.busy().count())
            .field("queued", &self.queue.len())
            .finish_non_exhaustive()
    }
}

impl Worker {
    fn start(program: &Path) -> Result<Self> {
        Ok(Self {
            child: Child::start(&mut Command::new(program))?,
            templates: Vec::new(),
            out: None,
            idle_since: Instant::now(),
        })
    }

    fn fits(&self, template: &Template) -> bool {
        self.templates.iter().any(|sent| sent.is(template))
            || (self.templates.len() < MAX_TEMPLATES
                && self
                    .templates
                    .iter()
                    .map(|sent| sent.wasm().len())
                    .sum::<usize>()
                    + template.wasm().len()
                    <= MAX_TEMPLATE_BYTES)
    }

    /// Queues `job` for the worker, to be answered by `deadline`.
    fn send(&mut self, job: Job, deadline: Instant, attempt: u64, retry: bool) -> Result<()> {
        let loaded = self
            .templates
            .iter()
            .position(|sent| sent.is(&job.template));
        let template = loaded.unwrap_or(self.templates.len());
        let request = encode_run(attempt, template, &job).ok_or(Error::Worker {
            agent: job.agent,
            reason: "state and invocation history exceed the worker frame limit",
        })?;
        if loaded.is_none() {
            let mut load = vec![LOAD];
            put_bytes(&mut load, job.template.wasm());
            self.child.send(&load);
            self.templates.push(job.template.clone());
        }
        self.child.send(&request);
        self.out = Some(Out {
            job,
            attempt,
            retry,
            since: Instant::now(),
            deadline,
        });
        Ok(())
    }

    /// The step's outcome once the worker has answered; an error if it broke the protocol or went
    /// away.
    fn exchange(&mut self, attempt: u64) -> Result<Option<Reply>> {
        match self.child.exchange(MAX_ANSWER)?.as_slice() {
            [] => Ok(None),
            [answer] => decode_reply(attempt, answer).map(Some),
            [_, _, ..] => Err(Error::Corrupt("worker: answered twice".into())),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Reply {
    Outcome(Status, Vec<Output>),
    Diverged,
}

fn decode_reply(attempt: u64, answer: &[u8]) -> Result<Reply> {
    let mut reader = Reader(answer);
    if reader.u64()? != attempt {
        return Err(Error::Corrupt("worker: wrong attempt".into()));
    }
    if reader.0 == [DIVERGED] {
        return Ok(Reply::Diverged);
    }
    let (status, outputs) = record::decode_outcome(reader)?;
    Ok(Reply::Outcome(status, outputs))
}

impl Queue {
    fn push(&mut self, job: Job) {
        if !self.waiting.contains_key(&job.tenant) {
            let used = self.used.entry(job.tenant).or_default();
            *used = (*used).max(self.clock);
        }
        self.waiting.entry(job.tenant).or_default().push_back(job);
    }

    fn pop_if(&mut self, ready: impl FnOnce(&Job) -> bool) -> Option<Job> {
        let (&tenant, jobs) = self
            .waiting
            .iter()
            .min_by_key(|(tenant, _)| self.used(**tenant))?;
        if !ready(jobs.front()?) {
            return None;
        }
        self.clock = self.used(tenant);
        let jobs = self.waiting.get_mut(&tenant)?;
        let job = jobs.pop_front();
        if jobs.is_empty() {
            self.waiting.remove(&tenant);
        }
        job
    }

    fn charge(&mut self, tenant: TenantId, time: Duration) {
        let used = self.used.entry(tenant).or_default();
        *used = used.saturating_add(time);
    }

    fn used(&self, tenant: TenantId) -> Duration {
        self.used.get(&tenant).copied().unwrap_or_default()
    }

    fn len(&self) -> usize {
        self.waiting.values().map(VecDeque::len).sum()
    }
}

/// Runs this process as a worker: locks it down, then runs the steps the node sends on stdin and
/// answers on stdout, until stdin closes.
pub fn serve_worker() -> Result<()> {
    lock_down(Sandbox::Worker)?;
    let mut requests = io::stdin().lock();
    let mut answers = io::stdout().lock();
    write_frame(&mut answers, &[])?;
    let mut templates = Vec::new();
    loop {
        let request = match read_frame(&mut requests, MAX_REQUEST as u64) {
            Ok(request) => request,
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        let mut request = Reader(&request);
        match request.byte()? {
            LOAD => templates.push(compile(request.bytes()?)),
            RUN => {
                let mut answer = request.u64()?.to_le_bytes().to_vec();
                match run(&templates, request)? {
                    Reply::Outcome(status, outputs) => {
                        record::encode_outcome(&mut answer, status, &outputs);
                    }
                    Reply::Diverged => answer.push(DIVERGED),
                }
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

fn encode_run(attempt: u64, template: usize, job: &Job) -> Option<Vec<u8>> {
    let mut run = vec![RUN];
    run.extend(attempt.to_le_bytes());
    run.extend((template as u64).to_le_bytes());
    run.extend((job.state.len() as u64).to_le_bytes());
    for (key, value) in &job.state {
        if run.len() + 16 + key.len() + value.len() > MAX_REQUEST {
            return None;
        }
        put_bytes(&mut run, key.as_bytes());
        put_bytes(&mut run, value.as_bytes());
    }
    let event_len = match &job.event {
        Event::Message(message) => 9 + message.len(),
        Event::Bounced { message, .. } => 17 + message.len(),
    };
    if run.len() + event_len + 8 > MAX_REQUEST {
        return None;
    }
    record::put_event(&mut run, &job.event);
    run.extend((job.replay.len() as u64).to_le_bytes());
    for step in &job.replay {
        let mut encoded = Vec::new();
        record::encode_step(&mut encoded, step);
        if run.len() + 8 + encoded.len() > MAX_REQUEST {
            return None;
        }
        put_bytes(&mut run, &encoded);
    }
    if run.len() + 41 + job.result.as_ref().map_or(0, |r| 8 + r.len()) > MAX_REQUEST {
        return None;
    }
    record::encode_inputs(&mut run, job.result.as_deref(), job.time, job.seed);
    Some(run)
}

/// A trap in new work resolves the step. A trap replaying committed work is a divergence.
fn run(templates: &[Option<Compiled>], mut request: Reader<'_>) -> Result<Reply> {
    let template = usize::try_from(request.u64()?)
        .ok()
        .and_then(|template| templates.get(template))
        .ok_or_else(|| Error::Corrupt("request: unknown template".into()))?;
    let mut state = State::new();
    for _ in 0..request.u64()? {
        state.insert(request.string()?, request.string()?);
    }
    let event = request.event()?;
    let mut replay = Vec::new();
    for _ in 0..request.u64()? {
        replay.push(record::decode_step(Reader(request.bytes()?))?);
    }
    let (result, time, seed) = record::decode_inputs(&mut request)?;

    let Some(mut live) = template
        .as_ref()
        .and_then(|compiled| Live::new(compiled, &state).ok())
    else {
        return Ok(if replay.is_empty() {
            Reply::Outcome(Status::Failed, Vec::new())
        } else {
            Reply::Diverged
        });
    };
    for step in &replay {
        let outcome = live.run(input(&event, step.result.as_deref()), step.time, step.seed);
        if !outcome.is_ok_and(|(status, outputs)| status == step.status && outputs == step.outputs)
        {
            return Ok(Reply::Diverged);
        }
    }
    let (status, outputs) = live
        .run(input(&event, result.as_deref()), time, seed)
        .unwrap_or((Status::Failed, Vec::new()));
    Ok(Reply::Outcome(status, outputs))
}

fn input<'a>(event: &'a Event, result: Option<&'a [u8]>) -> Input<'a> {
    match (result, event) {
        (Some(result), _) => Input::Result(result),
        (None, Event::Message(message)) => Input::Event(message),
        (None, Event::Bounced { handle, message }) => Input::Bounced {
            handle: *handle,
            message,
        },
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
            event: Event::Message(event.to_vec()),
            replay,
            result: result.map(<[u8]>::to_vec),
            time: 0,
            seed: [0; 32],
        }
    }

    /// Runs the counter's second step, replaying `first`, as a worker would.
    fn resume(first: Step) -> Reply {
        let job = job(COUNTER, b"increment", vec![first], Some(b"1"));
        let request = encode_run(1, 0, &job).unwrap();
        let templates = [Some(Compiled::new(COUNTER).unwrap())];
        run(&templates, Reader(&request[9..])).unwrap()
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
            Reply::Outcome(Status::Done, vec![put])
        );
    }

    #[test]
    fn replay_that_diverges_from_the_journal_is_not_a_guest_failure() {
        assert_eq!(resume(first_step(b"something else")), Reply::Diverged);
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
    fn workers_that_stop_reading_or_answering_return_a_host_fault_in_time() {
        // More than a pipe holds, so a worker that doesn't read can't take it.
        let job = || job(&vec![0; 1 << 20], b"", Vec::new(), None);
        let dir = tempfile::tempdir().unwrap();
        for script in ["exec sleep 60", "exec cat >/dev/null"] {
            let mut workers = Workers::new(&fake_worker(dir.path(), script));
            workers.step_time = Duration::from_millis(100);
            let started = Instant::now();
            assert!(
                matches!(workers.run(job()), Err(Error::Worker { .. })),
                "{script}"
            );
            assert_eq!(workers.attempt, 2);
            assert!(started.elapsed() < Duration::from_secs(5), "{script}");
            assert!(workers.running.values().all(Vec::is_empty), "{script}");
        }
    }

    /// An answer that a step finished, as `printf` takes it.
    fn done(attempt: u64) -> String {
        let mut outcome = attempt.to_le_bytes().to_vec();
        record::encode_outcome(&mut outcome, Status::Done, &[]);
        let mut frame = Vec::new();
        put_bytes(&mut frame, &outcome);
        frame.iter().fold(String::new(), |mut octal, byte| {
            write!(octal, "\\{byte:03o}").unwrap();
            octal
        })
    }

    #[test]
    fn a_repeated_answer_never_finishes_another_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let script = format!("printf '{0}{0}'; exec sleep 60", done(1));
        let mut workers = Workers::new(&fake_worker(dir.path(), &script));
        assert!(matches!(
            workers.run(job(b"", b"", Vec::new(), None)),
            Err(Error::Worker { .. })
        ));
        let mut answer = 10u64.to_le_bytes().to_vec();
        record::encode_outcome(&mut answer, Status::Done, &[]);
        assert!(decode_reply(11, &answer).is_err());
        assert_eq!(
            decode_reply(10, &answer).unwrap(),
            Reply::Outcome(Status::Done, Vec::new())
        );
    }

    #[test]
    fn warm_dispatch_respects_the_tenant_order_and_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_worker(dir.path(), "exec sleep 60");
        let mut workers = Workers::new(&program);
        workers.cores = 1;
        let warm = step_for(2, 2);
        let mut idle = Worker::start(&program).unwrap();
        idle.templates.push(warm.template.clone());
        workers.running.insert(warm.tenant, vec![idle]);
        workers.enqueue(step_for(1, 1)).unwrap();
        workers.enqueue(warm).unwrap();
        workers.dispatch_warm(Instant::now() + SECOND).unwrap();
        assert_eq!(workers.queue.len(), 2, "cold tenant must go first");
        assert_eq!(take(&mut workers.queue, SECOND), 1);
        workers.dispatch_warm(Instant::now()).unwrap();
        assert_eq!(workers.queue.len(), 1);
        workers.dispatch_warm(Instant::now() + SECOND).unwrap();
        assert_eq!(workers.queue.len(), 0);
        assert_eq!(workers.busy().count(), 1);
    }

    #[test]
    fn only_a_single_running_step_gets_a_bounded_poll() {
        let dir = tempfile::tempdir().unwrap();
        let mut workers = Workers::new(&fake_worker(dir.path(), "exec sleep 60"));
        let now = Instant::now();
        workers.enqueue(step_for(1, 1)).unwrap();
        assert_eq!(workers.lone_step_deadline(now, now + SECOND), None);
        workers.dispatch().unwrap();
        let now = Instant::now();
        let worker = workers.deadline().unwrap();
        let limit = now + Duration::from_micros(50);
        let batch = now + Duration::from_micros(10);
        assert_eq!(workers.lone_step_deadline(now, now + SECOND), Some(limit));
        assert_eq!(workers.lone_step_deadline(now, batch), Some(batch));
        assert_eq!(workers.lone_step_deadline(now, now), None);
        assert_eq!(
            workers.lone_step_deadline(
                worker.checked_sub(Duration::from_micros(1)).unwrap(),
                worker + SECOND
            ),
            Some(worker)
        );
        assert_eq!(workers.lone_step_deadline(worker, worker + SECOND), None);
        workers.enqueue(step_for(2, 2)).unwrap();
        assert_eq!(workers.lone_step_deadline(now, now + SECOND), None);
    }

    #[test]
    fn cold_starts_and_retries_keep_their_slots_until_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let mut workers = Workers::new(&fake_worker(dir.path(), "exec sleep 60"));
        workers.cores = 1;
        workers.enqueue(step_for(1, 1)).unwrap();
        workers.dispatch_warm(Instant::now() + STEP_TIME).unwrap();
        assert_eq!(workers.attempt, 0);
        assert_eq!(workers.capacity(), 1);

        workers.step_time = Duration::ZERO;
        workers.dispatch().unwrap();
        workers.pump().unwrap();
        assert_eq!(workers.retry.len(), 1);
        let now = Instant::now();
        assert_eq!(workers.lone_step_deadline(now, now + SECOND), None);
        assert_eq!(workers.capacity(), 1);
        workers.enqueue(step_for(2, 2)).unwrap();
        workers.dispatch_warm(Instant::now() + STEP_TIME).unwrap();
        assert_eq!(workers.attempt, 1);
        assert_eq!(workers.capacity(), 0);

        workers.dispatch().unwrap();
        assert_eq!(workers.attempt, 2);
        assert!(workers.busy().next().unwrap().out.as_ref().unwrap().retry);
        assert_eq!(workers.queue.len(), 1);
    }

    #[test]
    fn a_step_waits_for_a_free_core_whichever_tenant_it_is_for() {
        let dir = tempfile::tempdir().unwrap();
        let mut workers = Workers::new(&fake_worker(dir.path(), "exec sleep 60"));
        workers.cores = 1;
        workers.start(step_for(1, 1)).unwrap();
        workers.start(step_for(2, 2)).unwrap();
        assert_eq!((workers.busy().count(), workers.queue.len()), (1, 1));
        assert_eq!(workers.capacity(), 0);
        assert!(matches!(workers.start(step_for(3, 3)), Err(Error::Busy)));
    }

    const SECOND: Duration = Duration::from_secs(1);

    /// A step of `agent`'s, whose tenant is `tenant`.
    fn step_for(agent: u64, tenant: u64) -> Job {
        Job {
            agent: AgentId(agent),
            tenant: TenantId(tenant),
            ..job(b"", b"", Vec::new(), None)
        }
    }

    /// Takes the next step from `queue` and runs it for `time` on the only core. Returns its agent.
    fn take(queue: &mut Queue, time: Duration) -> u64 {
        let job = queue.pop_if(|_| true).unwrap();
        queue.charge(job.tenant, time);
        job.agent.0
    }

    #[test]
    fn a_tenant_with_many_steps_holds_up_no_other() {
        let mut queue = Queue::default();
        for agent in 1..=3 {
            queue.push(step_for(agent, 1));
        }
        queue.push(step_for(4, 2));
        let order: Vec<_> = (0..4).map(|_| take(&mut queue, SECOND)).collect();
        assert_eq!(order, [1, 4, 2, 3]);
    }

    #[test]
    fn a_tenant_that_comes_back_takes_turns_rather_than_catching_up() {
        let mut queue = Queue::default();
        // Tenant 1 has had the cores to itself for 101 seconds.
        queue.push(step_for(1, 1));
        take(&mut queue, 100 * SECOND);
        queue.push(step_for(2, 1));
        take(&mut queue, SECOND);
        queue.push(step_for(3, 2));
        queue.push(step_for(4, 2));
        queue.push(step_for(5, 1));
        let order: Vec<_> = (0..3).map(|_| take(&mut queue, 2 * SECOND)).collect();
        assert_eq!(order, [3, 5, 4]);
    }

    #[test]
    fn a_step_that_hangs_holds_up_no_other() {
        let dir = tempfile::tempdir().unwrap();
        // Each worker answers its first step and never another.
        let script = format!("printf '{}'; exec sleep 60", done(1));
        let mut workers = Workers::new(&fake_worker(dir.path(), &script));
        workers.cores = 2;
        let step = |seed| Job {
            seed: [seed; 32],
            ..job(b"", b"", Vec::new(), None)
        };

        assert_eq!(workers.run(step(1)).unwrap().status, Status::Done);
        workers.start(step(2)).unwrap();
        workers.program = fake_worker(dir.path(), &format!("printf '{}'; exec sleep 60", done(3)));
        assert_eq!(workers.run(step(3)).unwrap().status, Status::Done);
        assert_eq!(
            workers.busy().count(),
            1,
            "the step that hangs is still out"
        );
    }
}
