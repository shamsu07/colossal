//! What a leader has under way: jobs, calls that may repeat, and the time. It lives as long as the
//! lead, and knows nothing but the core's rows and tasks.
//!
//! What always holds:
//!
//! 1. An agent has at most one job out. Until its record is applied there is no other.
//! 2. A `repeat` or `keyed` attempt is out if and only if this leader applied the record that set
//!    its money aside. Those of earlier leaders are lost, and said to be.
//! 3. A `once` attempt is lost only once its gateway is [`gone`](Work::gone).
//! 4. There is at most one [`Tick`](Record::Tick) under way.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::{io, mem};

use colossal_core::{
    AgentChange, AgentRef, Applied, Attempt, Build, CodeVersion, Command, GatewayId, Record, Rows,
    Task, Time, next_wake, tasks,
};

use crate::action::Action;

mod calls;
#[cfg(any(test, feature = "faults"))]
mod invariants;
mod steps;
#[cfg(test)]
mod tests;

pub(crate) use calls::NEVER_LEFT;
use steps::Stepping;

pub(crate) struct Work {
    term: u64,
    /// The agents with a step to do or under way. All others sleep.
    steps: BTreeMap<AgentRef, Stepping>,
    /// Those of them that are [`Stepping::Ready`], in the order in which they became so.
    ready: VecDeque<AgentRef>,
    /// Those that are [`Stepping::Paused`], and the tick that ends it.
    paused: VecDeque<(u64, AgentRef)>,
    jobs: u64,
    /// The attempts that may repeat and are out.
    out: BTreeSet<Attempt>,
    /// The `once` attempts that a gateway may have sent, whoever led then.
    claimed: BTreeMap<GatewayId, BTreeSet<Attempt>>,
    /// What the records on their way say that versions are made of now.
    builds: BTreeMap<CodeVersion, Build>,
    wake: Wake,
    records: Vec<Record>,
    actions: Vec<Action>,
}

/// The next time at which something is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    Never,
    /// Or later, if what was due then has been cancelled.
    At(Time),
    /// A tick is under way. What is due after it is looked up when it is applied.
    Ticking,
}

/// What a record means to the leader that applies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum News {
    /// What came of this agent's job.
    Report(AgentRef),
    /// It may have ended what this agent's job is about.
    Interrupt(AgentRef),
    Settled(Attempt),
    Tick,
    Rebuilt(CodeVersion),
    Other,
}

impl From<&Record> for News {
    fn from(record: &Record) -> Self {
        match record {
            Record::Step(step) => Self::Report(step.agent),
            Record::Stuck { agent, .. } => Self::Report(*agent),
            Record::Settle { attempt, .. } => Self::Settled(*attempt),
            Record::Tick => Self::Tick,
            Record::Rebuild { code, .. } => Self::Rebuilt(*code),
            Record::Claim { .. } => Self::Other,
            Record::Outside { command, .. } => command.into(),
        }
    }
}

impl From<&Command> for News {
    fn from(command: &Command) -> Self {
        match command {
            Command::Agent { agent, change } => match change {
                AgentChange::End | AgentChange::Hold | AgentChange::EndTurn(_) => {
                    Self::Interrupt(*agent)
                }
                AgentChange::Program(_) | AgentChange::Limit(_) | AgentChange::Resume => {
                    Self::Other
                }
            },
            // Nobody works on a call any more that a person has to look into.
            Command::Decide(_)
            | Command::Settle { .. }
            | Command::Begin { .. }
            | Command::MakeBoundary { .. }
            | Command::Boundary { .. }
            | Command::PutProgram { .. }
            | Command::UseVersion { .. }
            | Command::TakeProgram { .. }
            | Command::RemoveProgram { .. }
            | Command::PutTool { .. }
            | Command::RemoveTool { .. }
            | Command::AddPerson { .. }
            | Command::RemovePerson { .. }
            | Command::Look { .. }
            | Command::MakeAgent { .. }
            | Command::Message { .. }
            | Command::Answer { .. } => Self::Other,
        }
    }
}

impl Work {
    /// Takes over from whoever led before, once the first entry of the own term is applied.
    pub(crate) fn begin(term: u64, rows: &dyn Rows) -> io::Result<Self> {
        let mut work = Self {
            term,
            steps: BTreeMap::new(),
            ready: VecDeque::new(),
            paused: VecDeque::new(),
            jobs: 0,
            out: BTreeSet::new(),
            claimed: BTreeMap::new(),
            builds: BTreeMap::new(),
            wake: Wake::Never,
            records: Vec::new(),
            actions: Vec::new(),
        };
        for task in tasks(rows) {
            match task? {
                Task::Step(agent) => work.step(agent),
                Task::Claim(attempt) => work.actions.push(Action::Claim(attempt)),
                Task::Send(attempt) | Task::Stop(attempt) => work.find(rows, attempt)?,
                Task::Wake(time, _) => {
                    // They come in their order, so no other is earlier.
                    work.wake = Wake::At(time);
                    break;
                }
            }
        }
        Ok(work)
    }

    /// Takes in a record that was applied to `rows`, and what came of it: nothing if it was refused.
    pub(crate) fn applied(
        &mut self,
        rows: &dyn Rows,
        news: News,
        applied: &Applied,
    ) -> io::Result<()> {
        match news {
            News::Report(agent) => self.reported(rows, agent)?,
            News::Interrupt(agent) => self.interrupted(rows, agent)?,
            News::Settled(attempt) => self.watch_no_more(rows, attempt)?,
            News::Tick => self.wake = Wake::first(rows)?,
            News::Rebuilt(code) => {
                self.builds.remove(&code);
            }
            News::Other => {}
        }
        for task in &applied.tasks {
            match *task {
                Task::Step(agent) => self.step(agent),
                Task::Claim(attempt) => self.actions.push(Action::Claim(attempt)),
                Task::Send(attempt) => self.send(rows, attempt)?,
                Task::Stop(attempt) => self.stop(rows, attempt)?,
                Task::Wake(time, _) => self.wake = self.wake.or_at(time),
            }
        }
        if applied.look_again {
            self.look_at_all(rows)?;
        }
        Ok(())
    }

    /// Agents and calls that stood still may go on.
    fn look_at_all(&mut self, rows: &dyn Rows) -> io::Result<()> {
        for task in tasks(rows) {
            match task? {
                Task::Step(agent) => self.step(agent),
                Task::Claim(attempt) => self.actions.push(Action::Claim(attempt)),
                // What was on its way stayed so.
                Task::Send(_) | Task::Stop(_) => {}
                Task::Wake(..) => break,
            }
        }
        Ok(())
    }

    /// Has done what is due, if `now` it is.
    pub(crate) fn look_at_time(&mut self, rows: &dyn Rows, now: Time) -> io::Result<()> {
        if !self.wake.is_due(now) {
            return Ok(());
        }
        self.wake = Wake::first(rows)?;
        if self.wake.is_due(now) {
            self.records.push(Record::Tick);
            self.wake = Wake::Ticking;
        }
        Ok(())
    }

    /// When [`look_at_time`](Self::look_at_time) has something to do next.
    pub(crate) fn next_wake(&self) -> Option<Time> {
        match self.wake {
            Wake::At(time) => Some(time),
            Wake::Never | Wake::Ticking => None,
        }
    }

    pub(crate) fn take_records(&mut self) -> Vec<Record> {
        mem::take(&mut self.records)
    }

    pub(crate) fn take_actions(&mut self) -> Vec<Action> {
        mem::take(&mut self.actions)
    }

    /// Ends with the lead, and with it all that is out. The next leader starts it again.
    pub(crate) fn end(mut self) -> Vec<Action> {
        let jobs = self.steps.values().filter_map(Stepping::job);
        self.actions.extend(jobs.map(Action::Forget));
        self.actions.extend(self.out.into_iter().map(Action::Stop));
        self.actions
    }
}

impl Wake {
    fn first(rows: &dyn Rows) -> io::Result<Self> {
        Ok(next_wake(rows)?.map_or(Self::Never, Self::At))
    }

    fn is_due(self, now: Time) -> bool {
        matches!(self, Self::At(time) if time <= now)
    }

    fn or_at(self, time: Time) -> Self {
        match self {
            Self::Never => Self::At(time),
            Self::At(earlier) => Self::At(earlier.min(time)),
            Self::Ticking => Self::Ticking,
        }
    }
}
