//! What stood still in a boundary, once that goes on: the leader looks for it among all that waits in
//! the agents of the same client or customer. That may be a lot, and everyone else waits meanwhile, so
//! it does so a part at a time.

use std::collections::BTreeSet;
use std::io;

use colossal_core::{BoundaryId, Prefix, Rows, Task, is_inside, waiting_of};

use super::Work;
use crate::action::Action;
use crate::rows;

/// How many tasks are looked at in one part.
const PART: usize = 200;

/// There is at most one for each client or customer.
#[derive(Debug)]
pub(super) struct Look {
    of: Prefix,
    /// Where to go on. None is the beginning.
    next: Option<Task>,
    /// What went on before the look began. It is never empty.
    resumed: BTreeSet<BoundaryId>,
    /// What went on since. It needs another look.
    late: BTreeSet<BoundaryId>,
}

impl Work {
    /// This boundary goes on.
    pub(super) fn look_inside(&mut self, rows: &dyn Rows, id: BoundaryId) -> io::Result<()> {
        let of = rows::boundary(rows, id)?.prefix;
        if let Some(look) = self.looks.iter_mut().find(|look| look.of == of) {
            let has_begun = look.next.is_some();
            let ids = if has_begun {
                &mut look.late
            } else {
                &mut look.resumed
            };
            ids.insert(id);
        } else {
            self.looks.push_back(Look {
                of,
                next: None,
                resumed: [id].into(),
                late: BTreeSet::new(),
            });
        }
        Ok(())
    }

    /// Does the next part, of each look in turn.
    pub(super) fn look_on(&mut self, rows: &dyn Rows) -> io::Result<()> {
        let Some(mut look) = self.looks.pop_front() else {
            return Ok(());
        };
        let mut tasks = waiting_of(rows, look.of, look.next.take());
        for task in tasks.by_ref().take(PART) {
            self.look_at(rows, &look.resumed, &task?)?;
        }
        look.next = tasks.next().transpose()?;
        if look.next.is_none() {
            look.resumed = std::mem::take(&mut look.late);
        }
        if !look.resumed.is_empty() {
            self.looks.push_back(look);
        }
        Ok(())
    }

    fn look_at(
        &mut self,
        rows: &dyn Rows,
        resumed: &BTreeSet<BoundaryId>,
        task: &Task,
    ) -> io::Result<()> {
        match *task {
            Task::Step(agent) => {
                if !self.steps.contains_key(&agent) && is_inside(rows, agent, resumed)? {
                    self.step(agent);
                }
            }
            Task::Claim(attempt) => {
                if is_inside(rows, attempt.call.agent, resumed)? {
                    self.actions.push(Action::Claim(attempt));
                }
            }
            // What was on its way stayed so.
            Task::Send(_) | Task::Stop(_) | Task::Wake(..) => {}
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "faults"))]
impl Look {
    /// All that it still looks for.
    pub(super) fn inside(&self) -> BTreeSet<BoundaryId> {
        self.resumed.union(&self.late).copied().collect()
    }
}
