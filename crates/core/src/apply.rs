//! Every change of the state, a file for each subject.
//!
//! [`apply`] checks a record against the state and carries it out. The files below add the
//! transitions to [`Changes`], and each kind of row is written in one of them only.

mod ask;
mod budget;
mod call;
mod due;
mod effect;
mod end;
mod mail;
mod make;
mod named;
mod step;
mod turn;
mod wait;

use crate::changes::Changes;
use crate::error::Result;
use crate::record::{Entry, Record};
use crate::rows::Rows;
use crate::task::Task;

/// Applies a saved record and returns the tasks that it made or renewed. A leader that gets the same
/// [`Task::Step`] twice runs the step once.
pub fn apply(rows: &mut dyn Rows, entry: Entry) -> Result<Vec<Task>> {
    let mut changes = Changes::new(rows, entry.number, entry.time)?;
    changes.apply(entry.record)?;
    let (written, tasks) = changes.finish()?;
    for (key, row) in written {
        match row {
            Some(row) => rows.put(key, row)?,
            None => rows.delete(&key)?,
        }
    }
    Ok(tasks)
}

impl Changes<'_> {
    fn apply(&mut self, record: Record) -> Result<()> {
        match record {
            Record::Outside { request, ask } => self.outside(request, ask),
            Record::Step(step) => self.step(step),
            Record::Hold {
                agent,
                turn,
                step,
                cause,
            } => self.stop_at(agent, (turn, step), cause),
            Record::Claim { attempt, gateway } => self.claim(attempt, gateway),
            Record::Settle { attempt, evidence } => self.settle(attempt, evidence),
            Record::Tick => Ok(self.tick()?),
        }
    }
}
