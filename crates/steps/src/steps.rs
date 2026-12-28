//! Jobs on their way through a worker, from the run that the core gives to what its record says.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;
use std::{io, mem};

use colossal_core::{
    Agent, AgentRef, BoundaryId, Build, CodeVersion, Input, Key, Micros, Name, Part, Rows, Run,
    StepNumber, StepResult, TurnNumber, find_version, items, limits, list_length, program_text,
    value,
};
use colossal_gateway::Prices;
use colossal_node::Ran;
use colossal_worker::{End, Limits, Pool, Setup, Task, Turn};
use rustix::event::PollFd;
use serde::Deserialize;

use crate::prices::listed;
use crate::programs::{
    Chore, Did, Fault, Health, Made, MakingId, News, Programs, Wanted, Workshop,
};
use crate::record::Asking;
use crate::text;

/// What a step may take (`kernel.md`, 3.1). Boundaries can't set other limits yet.
const STEP: Limits = Limits {
    memory: 64 << 20,
    time: Micros(150_000),
};

/// Jobs that wait for the starts of their programs. More of them come back after a pause.
const MOST_WAITING: usize = 1_000;

/// Runs agents' steps, and finds out whether programs load. Its caller polls it as it does the
/// [`Pool`] of workers within.
pub struct Steps {
    pool: Pool,
    programs: Programs,
    prices: Prices,
    /// The steps that the workers can take at once, and as many that are at hand when they are done.
    room: usize,
    last: u64,
    jobs: BTreeMap<Ticket, Job>,
    /// What the workers have.
    tasks: BTreeMap<colossal_worker::Ticket, Doing>,
    done: Vec<Done>,
    prepared: Vec<Prepared>,
}

/// Names a job or a program that is prepared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ticket(u64);

enum Doing {
    Step(Ticket),
    Start(MakingId),
}

struct Job {
    next: Input,
    boundary: BoundaryId,
    /// The boundary that has the program.
    owner: BoundaryId,
    stage: Stage,
}

enum Stage {
    /// The start of its program isn't ready.
    Waiting(Turn),
    /// A worker runs it from this start.
    Running(Made),
    /// Nobody knows yet whether its start is at fault.
    Failed(Failure),
}

struct Failure {
    ran: Ran,
    lines: Vec<String>,
    trouble: String,
}

/// What came of a job.
#[derive(Debug)]
pub struct Done {
    pub ticket: Ticket,
    /// For [`Node::ran`](colossal_node::Node::ran).
    pub ran: Ran,
    pub log: Log,
}

/// What the author of a program wants to know of a step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Log {
    /// The boundary that has the program.
    pub owner: BoundaryId,
    pub code: CodeVersion,
    pub agent: AgentRef,
    pub turn: TurnNumber,
    pub step: StepNumber,
    pub lines: Vec<String>,
    /// Why there is no result.
    pub trouble: Option<String>,
}

/// Whether a program loads.
#[derive(Debug)]
pub struct Prepared {
    pub ticket: Ticket,
    /// For the record that adds it.
    pub build: Result<Build, Fault>,
}

/// What the engine asks for, as `engine/README.md` describes it.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Read {
    Value(Name),
    Length(Name),
    List { name: Name, from: u64, to: u64 },
}

impl std::fmt::Debug for Steps {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let jobs: Vec<_> = self.jobs.keys().collect();
        formatter
            .debug_struct("Steps")
            .field("jobs", &jobs)
            .finish_non_exhaustive()
    }
}

/// An error means that the state or the folder of the starts can't be read. After one from the
/// state, this must not be used any more.
impl Steps {
    pub fn open(setup: Setup, workshop: Workshop) -> io::Result<Self> {
        Ok(Self {
            room: 2 * setup.processors,
            pool: Pool::new(setup),
            programs: Programs::open(workshop)?,
            prices: listed(),
            last: 0,
            jobs: BTreeMap::new(),
            tasks: BTreeMap::new(),
            done: Vec::new(),
            prepared: Vec::new(),
        })
    }

    /// Whether to take another job. One that is taken early only waits, and misses what happens
    /// meanwhile. Programs that load don't count, since each may take many seconds.
    pub fn has_room(&self) -> bool {
        let tasks = self.tasks.values();
        let steps = tasks.filter(|doing| matches!(doing, Doing::Step(_)));
        steps.count() < self.room
    }

    /// Runs the next step of this turn. `rows` are those that the run was made from, or later ones.
    /// None if it can't run now, which is [`Ran::NotRun`]: the agent has ended since, its program's
    /// version is gone, or too many jobs wait for the starts of their programs.
    pub fn start(&mut self, rows: &dyn Rows, run: &Run) -> io::Result<Option<Ticket>> {
        let agent = run.next.agent;
        let code = run.next.given.code;
        let Some(boundary) = head(rows, agent)?.map(|head| head.boundary) else {
            return Ok(None);
        };
        let Some((owner, version)) = find_version(rows, boundary, code)? else {
            return Ok(None);
        };
        let job = Job {
            next: run.next.clone(),
            boundary,
            owner,
            stage: Stage::Waiting(text::turn(run)?),
        };
        let wanted = Wanted {
            code,
            owner,
            build: version.build,
        };
        if let Some(made) = self.programs.ready(wanted) {
            let ticket = self.ticket();
            self.jobs.insert(ticket, job);
            self.run(ticket, made);
            return Ok(Some(ticket));
        }
        let is_waiting = |job: &&Job| matches!(job.stage, Stage::Waiting(_));
        let waiting = self.jobs.values().filter(is_waiting);
        if waiting.count() >= MOST_WAITING {
            return Ok(None);
        }
        let ticket = self.ticket();
        self.programs.want(wanted, ticket, || {
            let text = program_text(rows, owner, code)?;
            let text = text.ok_or_else(|| text::damaged("a program without its text"))?;
            // What is no text makes another start than the one in the row.
            Ok(String::from_utf8_lossy(&text).into_owned())
        })?;
        self.jobs.insert(ticket, job);
        Ok(Some(ticket))
    }

    /// Finds out whether a new program of this boundary loads, and keeps its start.
    pub fn prepare(&mut self, owner: BoundaryId, text: String) -> Ticket {
        let ticket = self.ticket();
        self.programs.prepare(owner, text, ticket);
        ticket
    }

    fn ticket(&mut self) -> Ticket {
        self.last += 1;
        Ticket(self.last)
    }

    /// Nobody wants to know any more what comes of this job.
    pub fn forget(&mut self, ticket: Ticket) {
        self.jobs.remove(&ticket);
    }

    /// Work for another thread.
    pub fn take_chore(&mut self) -> Option<Chore> {
        self.programs.take_chore()
    }

    pub fn did(&mut self, did: Did) {
        let news = self.programs.did(did);
        self.hear(news);
    }

    /// What tells that a worker has said something.
    pub fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        self.pool.poll_fds()
    }

    /// When to come back even if no worker has said anything. At once, if there is something to take.
    pub fn due(&self) -> Instant {
        let has_news = !self.done.is_empty() || !self.prepared.is_empty();
        if has_news || self.programs.has_chores() {
            return Instant::now();
        }
        self.pool.due()
    }

    /// Whether this machine fails at programs of our own, and should leave the work to others.
    pub fn is_sick(&self) -> bool {
        self.pool.is_sick()
    }

    /// Hears what the workers have to say, and starts what has room now.
    pub fn pump(&mut self, rows: &dyn Rows) -> io::Result<()> {
        let mut damage = None;
        let (jobs, tasks) = (&self.jobs, &self.tasks);
        let ended = self.pool.pump(|task, what| {
            let Some(Doing::Step(ticket)) = tasks.get(&task) else {
                // A program that only loads has no state.
                return None;
            };
            let agent = jobs.get(ticket)?.next.agent;
            read(rows, agent, what).unwrap_or_else(|error| {
                damage = Some(error);
                None
            })
        });
        if let Some(error) = damage {
            return Err(error);
        }
        for ended in ended {
            match self.tasks.remove(&ended.ticket) {
                Some(Doing::Step(ticket)) => self.end(rows, ticket, ended)?,
                Some(Doing::Start(id)) => {
                    let news = self.programs.loaded(id, ended.end);
                    self.hear(news);
                }
                None => {}
            }
        }
        Ok(())
    }

    /// The jobs that are done.
    pub fn take_done(&mut self) -> Vec<Done> {
        std::mem::take(&mut self.done)
    }

    /// What came of [`Self::prepare`].
    pub fn take_prepared(&mut self) -> Vec<Prepared> {
        std::mem::take(&mut self.prepared)
    }

    fn hear(&mut self, news: Option<News>) {
        match news {
            None => {}
            Some(News::Load(id, job)) => {
                let task = self.pool.start(job);
                self.tasks.insert(task, Doing::Start(id));
            }
            Some(News::Ready(tickets, made)) => {
                for ticket in tickets {
                    self.run(ticket, made.clone());
                }
            }
            Some(News::Lost(tickets, fault)) => {
                let ran = match fault {
                    Fault::Program(_) => Ran::NotLoaded,
                    Fault::OtherStart | Fault::Files(_) | Fault::NoWorker | Fault::Damaged => {
                        Ran::NotRun
                    }
                };
                for ticket in tickets {
                    if let Some(job) = self.jobs.remove(&ticket) {
                        let trouble = Some(fault.to_string());
                        self.done
                            .push(job.done(ticket, ran.clone(), Vec::new(), trouble));
                    }
                }
            }
            Some(News::Prepared(ticket, build)) => self.prepared.push(Prepared { ticket, build }),
            Some(News::Checked(ticket, health)) => self.checked(ticket, health),
        }
    }

    fn run(&mut self, ticket: Ticket, made: Made) {
        let Some(job) = self.jobs.get_mut(&ticket) else {
            return;
        };
        let start = made.start.clone();
        let running = Stage::Running(made);
        let Stage::Waiting(turn) = mem::replace(&mut job.stage, running) else {
            unreachable!("a job runs once");
        };
        let before = job.ran_before().0;
        let task = self.pool.start(colossal_worker::Job {
            boundary: job.boundary,
            start,
            limits: Limits {
                // The past may take longer than it did before, as on a busier machine.
                time: Micros(STEP.time.0 + 2 * before),
                ..STEP
            },
            task: Task::Run(turn),
        });
        self.tasks.insert(task, Doing::Step(ticket));
    }

    fn end(
        &mut self,
        rows: &dyn Rows,
        ticket: Ticket,
        ended: colossal_worker::Done,
    ) -> io::Result<()> {
        // Nobody may want to know.
        let Some(job) = self.jobs.remove(&ticket) else {
            return Ok(());
        };
        let Stage::Running(Made { build, .. }) = job.stage else {
            unreachable!("only a job that a worker has can end");
        };
        let lines = ended.log;
        let (ran, trouble) = match ended.end {
            End::Ran(ran) => match self.result(rows, &job, ran.outcome)? {
                None => (Ran::NotRun, None),
                Some(result) => {
                    let step = Ran::Step {
                        events: ran.events,
                        ran: Micros(ended.ran.0.saturating_sub(job.ran_before().0)),
                        digest: ran.digest,
                        result,
                        build,
                    };
                    (step, None)
                }
            },
            End::Diverged { step, outcomes } => {
                let outcomes = outcomes.join("\n");
                let trouble = format!("step {} came to something else: {outcomes}", step + 1);
                let ran = Ran::Diverged { build };
                let failure = Failure {
                    ran,
                    lines,
                    trouble,
                };
                self.suspect(ticket, job, failure);
                return Ok(());
            }
            End::Crashed(crash) => {
                let (ran, trouble) = (Ran::Crashed, crash.to_string());
                let failure = Failure {
                    ran,
                    lines,
                    trouble,
                };
                self.suspect(ticket, job, failure);
                return Ok(());
            }
            End::NotRun => (Ran::NotRun, Some(Fault::NoWorker.to_string())),
            End::Loaded(_) => unreachable!("the pool ends a task with what the task is for"),
        };
        self.done.push(job.done(ticket, ran, lines, trouble));
        Ok(())
    }

    /// Has the start of a job that failed looked at before the program is blamed.
    fn suspect(&mut self, ticket: Ticket, mut job: Job, failure: Failure) {
        if let Stage::Running(made) = mem::replace(&mut job.stage, Stage::Failed(failure)) {
            self.programs.check(ticket, made.start);
            self.jobs.insert(ticket, job);
        }
    }

    fn checked(&mut self, ticket: Ticket, health: Health) {
        let Some(mut job) = self.jobs.remove(&ticket) else {
            return;
        };
        let Stage::Failed(failure) = &mut job.stage else {
            unreachable!("only the start of a job that failed is looked at");
        };
        let lines = mem::take(&mut failure.lines);
        let (ran, trouble) = match health {
            Health::Whole => (failure.ran.clone(), mem::take(&mut failure.trouble)),
            Health::Damaged => {
                self.programs.lose(job.next.given.code);
                (Ran::NotRun, Fault::Damaged.to_string())
            }
        };
        self.done.push(job.done(ticket, ran, lines, Some(trouble)));
    }

    /// None if the agent has ended since.
    fn result(
        &self,
        rows: &dyn Rows,
        job: &Job,
        outcome: colossal_worker::Outcome,
    ) -> io::Result<Option<StepResult>> {
        let agent = job.next.agent;
        let Some(head) = head(rows, agent)? else {
            return Ok(None);
        };
        let asking = Asking {
            rows,
            agent,
            boundary: head.boundary,
            program: &head.program.name,
            prices: &self.prices,
        };
        asking.result(outcome).map(Some)
    }
}

impl Job {
    /// What the turn's steps so far took.
    fn ran_before(&self) -> Micros {
        Micros(limits::TURN.0.saturating_sub(self.next.given.left.time.0))
    }

    fn done(self, ticket: Ticket, ran: Ran, lines: Vec<String>, trouble: Option<String>) -> Done {
        let log = Log {
            owner: self.owner,
            code: self.next.given.code,
            agent: self.next.agent,
            turn: self.next.turn,
            step: self.next.step,
            lines,
            trouble,
        };
        Done { ticket, ran, log }
    }
}

fn head(rows: &dyn Rows, agent: AgentRef) -> io::Result<Option<Arc<Agent>>> {
    let row = rows.get(&Key::Agent(agent, Part::Head))?;
    row.map(Arc::try_from).transpose()
}

/// State as it was when the turn began. The program itself knows what the turn wrote.
fn read(rows: &dyn Rows, agent: AgentRef, what: &str) -> io::Result<Option<String>> {
    // Whoever asks for something else took the worker over, and has only itself to fool.
    let Ok(what) = serde_json::from_str(what) else {
        return Ok(None);
    };
    let begun = StepNumber(1);
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    Ok(match what {
        Read::Value(name) => value(rows, agent, &name, begun)?.map(text),
        Read::Length(name) => Some(list_length(rows, agent, &name, begun)?.to_string()),
        Read::List { name, from, to } => {
            let items = items(rows, agent, &name, from..to, begun)?;
            let items: Vec<String> = items.into_iter().map(text).collect();
            Some(format!("[{}]", items.join(",")))
        }
    })
}

#[cfg(test)]
mod tests;
