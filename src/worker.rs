//! Worker processes, which run agents' code apart from the node (L1-D7).
//!
//! A node starts workers from the `colossal-worker` program, each for one tenant, and sends each
//! one step at a time over its stdin and stdout, with no more steps out than there are cores. It never waits on a worker: it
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
}

struct Worker {
    child: Child,
    /// What the worker has been sent, in order.
    templates: Vec<Template>,
    out: Option<Out>,
}

/// The step a worker runs.
struct Out {
    /// What to answer if the worker doesn't.
    answer: Answer,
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
            cores: thread::available_parallelism().map_or(1, NonZeroUsize::get),
            running: HashMap::new(),
            queue: Queue::default(),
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
        self.queue.push(job);
        self.dispatch()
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

    /// Moves the steps out along as far as their pipes allow now, and fails those out of time.
    /// Fails as [`Workers::run`] does.
    pub(crate) fn pump(&mut self) -> Result<()> {
        let now = Instant::now();
        for (tenant, workers) in &mut self.running {
            workers.retain_mut(|worker| {
                let Some(out) = worker.out.take() else {
                    return true;
                };
                let (answer, keep) = match worker.exchange() {
                    Ok(Some((status, outputs))) => (
                        Answer {
                            status,
                            outputs,
                            ..out.answer
                        },
                        true,
                    ),
                    Ok(None) if now < out.deadline => {
                        worker.out = Some(out);
                        return true;
                    }
                    // It may be compromised, so it runs nothing more.
                    Ok(None) | Err(_) => (out.answer, false),
                };
                self.queue
                    .charge(*tenant, now.saturating_duration_since(out.since));
                self.answers.push(answer);
                keep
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

    /// Starts waiting steps on the cores that are free. A tenant gets a new worker only when its
    /// others are busy, so it never has more than there are cores.
    fn dispatch(&mut self) -> Result<()> {
        let mut busy = self.busy().count();
        while busy < self.cores
            && let Some(job) = self.queue.pop()
        {
            let workers = self.running.entry(job.tenant).or_default();
            let steps = u32::try_from(job.replay.len() + 1).unwrap_or(u32::MAX);
            let deadline = Instant::now() + self.step_time * steps;
            if let Some(worker) = workers.iter_mut().find(|worker| worker.out.is_none()) {
                worker.send(&job, deadline);
            } else {
                let mut worker = Worker::start(&self.program)?;
                worker.send(&job, deadline);
                workers.push(worker);
            }
            busy += 1;
        }
        Ok(())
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
        })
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
            self.child.send(&load);
            self.templates.push(job.template.clone());
            self.templates.len() - 1
        };
        self.child.send(&encode_run(template, job));
        self.out = Some(Out {
            answer: job.answer(Status::Failed, Vec::new()),
            since: Instant::now(),
            deadline,
        });
    }

    /// The step's outcome once the worker has answered; an error if it broke the protocol or went
    /// away.
    fn exchange(&mut self) -> Result<Option<(Status, Vec<Output>)>> {
        match self.child.exchange(MAX_ANSWER)?.as_slice() {
            [] => Ok(None),
            [answer] => record::decode_outcome(Reader(answer)).map(Some),
            [_, _, ..] => Err(Error::Corrupt("worker: answered twice".into())),
        }
    }
}

impl Queue {
    fn push(&mut self, job: Job) {
        if !self.waiting.contains_key(&job.tenant) {
            let used = self.used.entry(job.tenant).or_default();
            *used = (*used).max(self.clock);
        }
        self.waiting.entry(job.tenant).or_default().push_back(job);
    }

    fn pop(&mut self) -> Option<Job> {
        let (&tenant, _) = self
            .waiting
            .iter()
            .min_by_key(|(tenant, _)| self.used(**tenant))?;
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
    record::put_event(&mut run, &job.event);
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
    let event = request.event()?;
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
        let outcome = live.run(input(&event, step.result.as_deref()), step.time, step.seed);
        if !outcome.is_ok_and(|(status, outputs)| status == step.status && outputs == step.outputs)
        {
            return Ok(None);
        }
    }
    Ok(live.run(input(&event, result.as_deref()), time, seed).ok())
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
    fn a_step_waits_for_a_free_core_whichever_tenant_it_is_for() {
        let dir = tempfile::tempdir().unwrap();
        let mut workers = Workers::new(&fake_worker(dir.path(), "exec sleep 60"));
        workers.cores = 1;
        workers.start(step_for(1, 1)).unwrap();
        workers.start(step_for(2, 2)).unwrap();
        assert_eq!((workers.busy().count(), workers.queue.len()), (1, 1));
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
        let job = queue.pop().unwrap();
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
        let script = format!("printf '{}'; exec sleep 60", done());
        let mut workers = Workers::new(&fake_worker(dir.path(), &script));
        workers.cores = 2;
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
