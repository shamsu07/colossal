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

use std::collections::HashMap;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{fmt, mem, thread};

use rustix::event::{self, PollFd, Timespec};
use rustix::io::Errno;

use crate::agent::{Answer, Event, Job, Response, Status, Template, TenantId};
use crate::child::Child;
use crate::record::{Reader, read_frame, write_frame};
use crate::sandbox::{Sandbox, lock_down};
use crate::{Error, Result};

#[cfg(test)]
mod cost;
mod guest;
mod protocol;
mod queue;

use guest::{Compiled, Input, Live};
use protocol::{MAX_ANSWER, MAX_REQUEST, Reply, decode_reply, encode_load, encode_run};
use queue::Queue;
pub(crate) use queue::Room;

// One running and one queued wave, each with its own copies of state and history.
const MAX_CORES: usize = 16;
/// Processes at once, idle ones included. An idle one costs memory, but a tenant that lost its own
/// waits for a new one to start and compile its agents again.
const MAX_WORKERS: usize = 64;
/// Steps running and waiting at once, beyond one for each tenant.
const MAX_STEPS: usize = 64;
const MAX_TEMPLATES: usize = 128;
const MAX_TEMPLATE_BYTES: usize = 32 << 20;
const IDLE_TIME: Duration = Duration::from_secs(30);

/// How long a worker may take over each step it runs or replays, compiling included. Fuel ends a
/// step long before, so only a worker that has left Wasm, or a stalled machine, takes longer.
/// Budgets stay gas: this only frees a worker's lane from one that has stopped.
const STEP_TIME: Duration = Duration::from_secs(10);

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

    /// Keep at most one wave of a tenant's jobs waiting behind a running wave. Until there is room
    /// the runtime can leave the agent's state on disk.
    pub(crate) fn room(&self) -> Room {
        let mut room = Room::new(2 * self.cores, MAX_STEPS);
        let running = self.busy().filter_map(|worker| worker.out.as_ref());
        let jobs = running.map(|out| &out.job).chain(&self.retry);
        for job in jobs.chain(self.queue.jobs()) {
            room.take(job.tenant);
        }
        room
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
        if !self.room().fits(job.tenant) {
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
        if self.running.values().map(Vec::len).sum::<usize>() < MAX_WORKERS {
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
            self.child.send(&encode_load(job.template.wasm()));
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
            protocol::LOAD => templates.push(compile(request.bytes()?)),
            protocol::RUN => {
                let attempt = request.u64()?;
                let reply = run(&templates, request)?;
                write_frame(&mut answers, &protocol::encode_reply(attempt, &reply))?;
            }
            _ => return Err(Error::Corrupt("request: unknown kind".into())),
        }
    }
}

/// `None` if the template doesn't compile, which fails each of its steps.
fn compile(wasm: &[u8]) -> Option<Compiled> {
    Compiled::new(wasm, 1)
        .inspect_err(|err| eprintln!("a template does not compile, so its steps fail: {err:#}"))
        .ok()
}

/// A trap in new work resolves the step. A trap replaying committed work is a divergence.
fn run(templates: &[Option<Compiled>], request: Reader<'_>) -> Result<Reply> {
    let protocol::Run {
        template,
        state,
        event,
        replay,
        response,
        time,
        seed,
    } = protocol::decode_run(request)?;
    let template = usize::try_from(template)
        .ok()
        .and_then(|template| templates.get(template))
        .ok_or_else(|| Error::Corrupt("request: unknown template".into()))?;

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
        let outcome = live.run(input(&event, step.response.as_ref()), step.time, step.seed);
        if !outcome.is_ok_and(|(status, outputs)| step.matches(status, &outputs)) {
            return Ok(Reply::Diverged);
        }
    }
    let (status, outputs) = live
        .run(input(&event, response.as_ref()), time, seed)
        .unwrap_or((Status::Failed, Vec::new()));
    Ok(Reply::Outcome(status, outputs))
}

fn input<'a>(event: &'a Event, response: Option<&'a Response>) -> Input<'a> {
    match (response, event) {
        (Some(Response::Answer(result)), _) => Input::Result(result),
        (Some(Response::Failed(reason)), _) => Input::Failed(reason),
        (None, Event::Message(message)) => Input::Event(message),
        (None, Event::Bounced { handle, message }) => Input::Bounced {
            handle: *handle,
            message,
        },
    }
}

#[cfg(test)]
pub(super) mod tests;
