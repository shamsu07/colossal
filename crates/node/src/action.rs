//! What a node wants done, and the words in which it hears what came of it.

use colossal_core::{
    AgentRef, Attempt, Build, Caller, Digest, GatewayId, Micros, RecordNumber, Refusal, RequestId,
    Run, StepResult, Terms, Time, ToolRequest,
};

use crate::chore::Chore;
use crate::ids::{Asker, NodeId};
use crate::message::Message;

/// See [`Node::take_actions`](crate::Node::take_actions).
#[derive(Debug)]
pub enum Action {
    /// Send this to that machine. It may be lost, come late or come twice.
    Tell(NodeId, Message),
    /// Give this to who asked.
    Answer(Asker, Answer),
    /// The [`reply`](colossal_core::reply()) to this request is there, for whoever waits for it on
    /// this machine. Nobody hears it of a request that was settled while this machine was behind and
    /// got a copy, so look again now and then.
    Settled(Caller, RequestId),
    /// Nobody wants to know any more what comes of this job.
    Forget(JobId),
    /// Choose a gateway for this `once` call, start one if need be, and name it with
    /// [`Node::claim`](crate::Node::claim). Until then the call waits, but not beyond its deadline.
    Claim(Attempt),
    /// Send this attempt, and say with [`Node::settled`](crate::Node::settled) what became of it.
    Call(Errand),
    /// Nobody waits for this attempt any more. End it, and say what became of it all the same.
    Stop(Attempt),
    /// Run this on another thread, and give the result to [`Node::did`](crate::Node::did).
    Do(Chore),
}

/// What it takes to send an attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Errand {
    pub attempt: Attempt,
    /// The only one that may send it, if this is a `once` call. Any other goes through any gateway.
    pub gateway: Option<GatewayId>,
    pub terms: Terms,
    /// Nobody waits for longer. An attempt that hasn't left by then must not leave any more.
    pub deadline: Time,
    pub request: ToolRequest,
}

/// A step for a worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: JobId,
    pub run: Run,
}

/// Names a job for as long as its node is open. Whatever comes of an older one is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JobId {
    pub(crate) agent: AgentRef,
    pub(crate) term: u64,
    pub(crate) number: u64,
}

/// What came of a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ran {
    Step {
        /// How many of its events the step was given, from the first.
        events: u32,
        ran: Micros,
        digest: Digest,
        result: StepResult,
        /// What the program began with.
        build: Build,
    },
    /// It ended its worker, and a second one when it ran alone.
    Crashed,
    /// Running the turn's past steps again gave something else.
    Diverged { build: Build },
    /// Its program doesn't load on this machine's engine.
    NotLoaded,
    /// No worker could take it, and it is not at fault. It comes again after a pause.
    NotRun,
}

/// What came of a question or a submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// It was accepted in this record, now or when it was asked for before.
    Done(RecordNumber),
    Refused(Refusal),
    /// The rows are now at least as new as the question.
    Current,
    /// There is too much under way for new work. Nothing was done.
    Busy,
    /// The disks have no room for new work. Nothing was done.
    Full,
    /// Nobody can say what became of it, since the lead was lost or never found. Ask again. A
    /// request that did count is recognised by its id.
    AskAgain,
}
