//! Every change of the state, a file for each subject.
//!
//! [`apply`] checks a record against the state and carries it out. The files below add the
//! transitions to [`Changes`], and each kind of row is written in one of them only.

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

use crate::boundary::Boundary;
use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::ids::BoundaryId;
use crate::record::{Entry, Record};
use crate::rows::{Key, Rows, read};
use crate::state;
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
            Record::MakeBoundary { id, parent, limits } => {
                self.make_boundary(id, Boundary::new(parent, limits))
            }
            Record::SetLimits { id, limits } => {
                self.boundary(id)?;
                self.update(Key::Boundary(id), |boundary: &mut Boundary| {
                    boundary.limits = limits;
                })?;
                Ok(())
            }
            Record::MakeAgent { request, new } => self.make_agent(request, new),
            Record::Message { request, to, text } => self.message(request, to, text),
            Record::Upgrade { agent, code } => {
                state::living(self, agent)?;
                Ok(self.update_agent(agent, |agent| agent.code = code)?)
            }
            Record::End { agent } => {
                state::living(self, agent)?;
                Ok(self.end(agent)?)
            }
            Record::Step(step) => self.step(step),
            Record::Hold { agent, cause } => self.hold(agent, cause),
            Record::Resume { agent } => self.resume(agent),
            Record::EndTurn { agent, turn } => self.end_turn(agent, turn),
            Record::Claim { attempt, gateway } => self.claim(attempt, gateway),
            Record::Settle { attempt, evidence } => self.settle(attempt, evidence),
            Record::Answer { question, text } => self.answer(question, text),
            Record::Tick => Ok(self.tick()?),
        }
    }

    fn boundary(&self, id: BoundaryId) -> Result<Boundary> {
        Ok(read(self, &Key::Boundary(id))?.ok_or(Refusal::NoBoundary)?)
    }
}
