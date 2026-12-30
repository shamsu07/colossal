//! Every change of the state, a file for each subject.
//!
//! [`apply`] checks a record against the state and carries it out. The files below add the
//! transitions to [`Changes`], and each kind of row is written in one of them only.

mod budget;
mod call;
mod command;
mod delete;
mod door;
mod due;
mod effect;
mod end;
mod mail;
mod make;
mod named;
mod pace;
mod people;
mod program;
mod reply;
mod restore;
mod step;
mod tool;
mod tool_key;
mod turn;
mod wait;

use crate::changes::Changes;
use crate::error::Result;
use crate::ids::{BoundaryId, Caller, RequestId};
use crate::record::{Entry, Record};
use crate::rows::Rows;
use crate::task::Task;

/// What a leader has to know about a record that was applied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The tasks that it made or renewed. A leader that gets the same [`Task::Step`] twice runs the
    /// step once.
    pub tasks: Vec<Task>,
    /// The requests that it settled, whose callers may be waiting for the [`reply`](crate::reply()).
    pub settled: Vec<(Caller, RequestId)>,
    /// The boundary that goes on. What stood still with it may go on too, so the leader has to look for
    /// it among all that is [`waiting_of`](crate::waiting_of) the same client or customer.
    pub resumed: Option<BoundaryId>,
}

/// Applies a saved record.
pub fn apply(rows: &mut dyn Rows, entry: Entry) -> Result<Applied> {
    let mut changes = Changes::new(rows, entry.number, entry.time)?;
    changes.apply(entry.record)?;
    changes.plan_steps()?;
    let (written, applied) = changes.finish()?;
    for (key, row) in written {
        match row {
            Some(row) => rows.put(key, row)?,
            None => rows.delete(&key)?,
        }
    }
    Ok(applied)
}

impl Changes<'_> {
    fn apply(&mut self, record: Record) -> Result<()> {
        match record {
            Record::Outside { request, command } => self.outside(request, command),
            Record::Step(step) => self.step(step),
            Record::Stuck {
                agent,
                turn,
                step,
                cause,
            } => self.stop_at(agent, (turn, step), cause),
            Record::Claim { attempt, gateway } => self.claim(attempt, gateway),
            Record::Settle { attempt, evidence } => self.settle(attempt, evidence),
            Record::Tick => Ok(self.tick()?),
            Record::Rebuild {
                boundary,
                code,
                build,
            } => self.rebuild(boundary, code, build),
            Record::Restore { name, key } => self.restore(name, key),
        }
    }
}
