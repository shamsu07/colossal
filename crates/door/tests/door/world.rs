//! A stand-in for the kernel: the real core on rows in memory, agents whose code does what their
//! messages say, and a provider that says what a test tells it to.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use colossal_core::testing::State;
use colossal_core::{
    AgentRef, Attempt, BoundaryId, Digest, Entry, Error, Evidence, GatewayId, Micros, Next, Record,
    RecordNumber, Refusal, Rows, Seed, Step, StepResult, StuckCause, Task, apply, next_run,
    next_wake,
};
use colossal_node::{Answer, Submission};

use crate::desk::{Post, clock};
use crate::script::{self, CRASH};

type Submitter = Box<dyn FnOnce(Answer) + Send>;
type Reader = Box<dyn FnOnce(Option<&dyn Rows>) + Send>;
type Preparer = Box<dyn FnOnce(Result<Digest, String>) + Send>;

enum News {
    Submit(Box<Submission>, Submitter),
    Read(Reader),
    Prepare(String, Preparer),
    Settle(Attempt, Evidence),
    /// So many of the next changes hear this, and questions too if it isn't [`Fault::Busy`].
    Refuse(Fault, usize),
    Stop,
}

/// What a node may say instead of doing something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    Busy,
    AskAgain,
}

/// The same way in as that of a server.
#[derive(Clone)]
pub(crate) struct Handle(Sender<News>);

pub(crate) struct World {
    handle: Handle,
    /// Each call that is at the provider.
    calls: Receiver<Attempt>,
    thread: Option<JoinHandle<()>>,
}

struct Kernel {
    rows: State,
    record: RecordNumber,
    tasks: VecDeque<Task>,
    faults: (Fault, usize),
    desk: Post,
    provider: Sender<Attempt>,
}

impl Handle {
    pub(crate) fn submit(
        &self,
        submission: Submission,
        then: impl FnOnce(Answer) + Send + 'static,
    ) {
        // If the world has stopped, `then` is dropped without a call, as a server does.
        let _ = self
            .0
            .send(News::Submit(Box::new(submission), Box::new(then)));
    }

    /// What a program's start is like, or why it doesn't load, in words for its author.
    pub(crate) fn prepare(
        &self,
        _owner: BoundaryId,
        text: String,
        then: impl FnOnce(Result<Digest, String>) + Send + 'static,
    ) {
        let _ = self.0.send(News::Prepare(text, Box::new(then)));
    }

    pub(crate) fn read(&self, then: impl FnOnce(Option<&dyn Rows>) + Send + 'static) {
        let _ = self.0.send(News::Read(Box::new(then)));
    }
}

impl World {
    pub(crate) fn start(desk: Post) -> Self {
        let (news, inbox) = channel();
        let (provider, calls) = channel();
        let mut kernel = Kernel {
            rows: State::new(),
            record: RecordNumber(0),
            tasks: VecDeque::new(),
            faults: (Fault::Busy, 0),
            desk,
            provider,
        };
        let thread = thread::spawn(move || kernel.run(&inbox));
        Self {
            handle: Handle(news),
            calls,
            thread: Some(thread),
        }
    }

    pub(crate) fn handle(&self) -> Handle {
        self.handle.clone()
    }

    /// The next call that goes out.
    pub(crate) fn next_call(&self) -> Attempt {
        let call = self.calls.recv_timeout(PATIENCE);
        call.expect("a call goes out")
    }

    pub(crate) fn answer(&self, attempt: Attempt, answer: &str) {
        let answer = script::response(answer);
        let cost = script::PRICE;
        self.settle(attempt, Evidence::Answered { answer, cost });
    }

    /// Nobody knows what became of it.
    pub(crate) fn lose(&self, attempt: Attempt) {
        self.settle(attempt, Evidence::Lost);
    }

    fn settle(&self, attempt: Attempt, evidence: Evidence) {
        let _ = self.handle.0.send(News::Settle(attempt, evidence));
    }

    pub(crate) fn refuse(&self, fault: Fault, times: usize) {
        let _ = self.handle.0.send(News::Refuse(fault, times));
    }
}

/// For whatever a test waits for.
pub(crate) const PATIENCE: Duration = Duration::from_secs(20);

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.handle.0.send(News::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Kernel {
    fn run(&mut self, inbox: &Receiver<News>) {
        loop {
            while let Some(task) = self.tasks.pop_front() {
                self.work(&task);
            }
            let wake = next_wake(&self.rows).expect("rows in memory can be read");
            let pause = wake.map_or(PATIENCE, |wake| {
                Duration::from_millis(wake.0.saturating_sub(clock().0))
            });
            match inbox.recv_timeout(pause) {
                Ok(News::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(news) => self.hear(news),
                Err(RecvTimeoutError::Timeout) => {
                    let _ = self.apply(Record::Tick);
                }
            }
        }
    }

    fn hear(&mut self, news: News) {
        match news {
            News::Submit(submission, then) => {
                let answer = match self.fault() {
                    Some(Fault::Busy) => Answer::Busy,
                    Some(Fault::AskAgain) => Answer::AskAgain,
                    None => self.submit(*submission),
                };
                then(answer);
            }
            // Reading is never too much for a node.
            News::Read(then) if self.faults.0 == Fault::Busy => then(Some(&self.rows)),
            News::Read(then) => match self.fault() {
                Some(_) => then(None),
                None => then(Some(&self.rows)),
            },
            // Programs of tests are any text but this.
            News::Prepare(text, then) => then(if text.starts_with("syntax error") {
                Err("SyntaxError: line 1".to_owned())
            } else {
                Ok(Digest::of(text.as_bytes()))
            }),
            News::Settle(attempt, evidence) => {
                let _ = self.apply(Record::Settle { attempt, evidence });
            }
            News::Refuse(fault, times) => self.faults = (fault, times),
            News::Stop => {}
        }
    }

    fn fault(&mut self) -> Option<Fault> {
        self.faults.1 = self.faults.1.checked_sub(1)?;
        Some(self.faults.0)
    }

    fn submit(&mut self, submission: Submission) -> Answer {
        let Submission { request, command } = submission;
        match self.apply(Record::Outside { request, command }) {
            Ok(()) => Answer::Done(self.record),
            Err(Refusal::Repeated(record)) => Answer::Done(record),
            Err(refusal) => Answer::Refused(refusal),
        }
    }

    fn apply(&mut self, record: Record) -> Result<(), Refusal> {
        self.record.0 += 1;
        let entry = Entry {
            number: self.record,
            time: clock(),
            record,
        };
        let applied = match apply(&mut self.rows, entry) {
            Ok(applied) => applied,
            Err(Error::Refused(refusal)) => return Err(refusal),
            Err(Error::Rows(error)) => panic!("rows in memory can be read: {error}"),
        };
        self.tasks.extend(applied.tasks);
        for (caller, id) in applied.settled {
            self.desk.settled(caller, id);
        }
        Ok(())
    }

    fn work(&mut self, task: &Task) {
        match *task {
            Task::Step(agent) => self.step(agent),
            Task::Claim(attempt) => {
                let gateway = GatewayId(1);
                let _ = self.apply(Record::Claim { attempt, gateway });
            }
            Task::Send(attempt) => {
                let _ = self.provider.send(attempt);
            }
            Task::Stop(attempt) => {
                let evidence = Evidence::Lost;
                let _ = self.apply(Record::Settle { attempt, evidence });
            }
            Task::Wake(..) => {}
        }
    }

    fn step(&mut self, agent: AgentRef) {
        let run = next_run(&self.rows, agent, clock(), Seed([0; 32]));
        // It may have ended meanwhile.
        let Ok(Next::Step(run)) = run else {
            return;
        };
        let mut inputs: Vec<_> = run.past.into_iter().map(|(input, _)| input).collect();
        inputs.push(run.next);
        let result = script::run(&inputs);
        let last = inputs.pop().expect("there is a next step");
        let (turn, step) = (last.turn, last.step);
        let record = if result == StepResult::Failed(CRASH.to_owned()) {
            let cause = StuckCause::Crashed;
            Record::Stuck {
                agent,
                turn,
                step,
                cause,
            }
        } else {
            Record::Step(Step {
                agent,
                turn,
                step,
                given: last.given,
                events: u32::try_from(last.events.len()).expect("a step has few events"),
                ran: Micros(100),
                digest: colossal_core::Digest([0; 32]),
                result,
            })
        };
        let _ = self.apply(record);
    }
}

/// Waits until something holds, for as long as tests wait for anything.
pub(crate) fn wait_until(mut holds: impl FnMut() -> bool) {
    let end = Instant::now() + PATIENCE;
    while !holds() {
        assert!(Instant::now() < end, "it takes too long");
        thread::sleep(Duration::from_millis(5));
    }
}
