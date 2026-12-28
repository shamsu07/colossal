use colossal_core::{AgentId, Command, Due, Key, Record, Task};
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// One of 64 ranges of agent ids, with all rows of its agents, or the rows that belong to no agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Partition(u8);

/// How many logs have owned a partition so far. A record from a former owner has a lower one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OwnerCount(pub u32);

impl Partition {
    pub(crate) const COUNT: usize = 65;

    /// Boundaries with all that is theirs, receipts and the clock.
    pub const SHARED: Self = Self(0);

    pub fn all() -> impl Iterator<Item = Self> {
        (0..=64).map(Self)
    }

    pub fn of(agent: AgentId) -> Self {
        let range = u8::try_from(agent.0 >> 122).expect("6 bits are left");
        Self(range + 1)
    }

    pub(crate) fn number(self) -> u8 {
        self.0
    }

    pub(crate) fn next(self) -> Option<Self> {
        (self.0 < 64).then(|| Self(self.0 + 1))
    }

    /// The partition that the bytes of a key begin with.
    pub(crate) fn of_bytes(key: &[u8]) -> Result<Self> {
        match key.first() {
            Some(&number @ 0..=64) => Ok(Self(number)),
            Some(_) | None => Err(Error::Damaged("partition")),
        }
    }

    pub(crate) fn of_key(key: &Key) -> Self {
        match key {
            Key::Clock | Key::HashKey | Key::Boundary(..) | Key::Request(..) => Self::SHARED,
            Key::Address(id) => Self::of(*id),
            Key::Agent(agent, _) => Self::of(agent.id),
            Key::Task(task) => Self::of_task(task),
        }
    }

    fn of_task(task: &Task) -> Self {
        let agent = match task {
            Task::Step(agent) => agent,
            Task::Claim(attempt) | Task::Send(attempt) | Task::Stop(attempt) => &attempt.call.agent,
            Task::Wake(_, due) => match due {
                Due::Forget(..) | Due::DropVersion(..) | Due::Clear(..) => return Self::SHARED,
                Due::Deadline(agent, _)
                | Due::Step(agent)
                | Due::Deliver(agent, _)
                | Due::Trim(agent, _)
                | Due::Discard(agent, _)
                | Due::End(agent)
                | Due::GiveUp(agent)
                | Due::DropReply(agent, _)
                | Due::Erase(agent) => agent,
                Due::Retry(call) => &call.agent,
            },
        };
        Self::of(agent.id)
    }

    pub(crate) fn of_record(record: &Record) -> Self {
        let agent = match record {
            Record::Outside { command, .. } => return Self::of_command(command),
            Record::Tick | Record::Rebuild { .. } | Record::Restore { .. } => {
                return Self::SHARED;
            }
            Record::Stuck { agent, .. } => agent.id,
            Record::Step(step) => step.agent.id,
            Record::Claim { attempt, .. } | Record::Settle { attempt, .. } => attempt.call.agent.id,
        };
        Self::of(agent)
    }

    fn of_command(command: &Command) -> Self {
        let agent = match command {
            Command::Begin { .. }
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
            // These go by a name, and the key that makes it an id is among the shared rows.
            | Command::MakeAgent { .. }
            | Command::Message { .. } => return Self::SHARED,
            Command::Agent { agent, .. } => agent.id,
            Command::Answer { question, .. } => question.agent.id,
            Command::Decide(decision) => decision.call.agent.id,
            Command::Settle { attempt, .. } => attempt.call.agent.id,
        };
        Self::of(agent)
    }
}
