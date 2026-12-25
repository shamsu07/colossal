//! What time brings.

use std::io;

use crate::changes::Changes;
use crate::ids::CallName;
use crate::limits;
use crate::rows::{Key, Rows};
use crate::state;
use crate::task::{Due, Task, dues};

impl Changes<'_> {
    /// Does what is due, the earliest first.
    pub(super) fn tick(&mut self) -> io::Result<()> {
        for _ in 0..limits::DUE_IN_TICK {
            let first = dues(self).next().transpose()?;
            let Some((time, due)) = first.filter(|(time, _)| *time <= self.now) else {
                break;
            };
            self.delete(&Key::Task(Task::Wake(time, due.clone())))?;
            self.fall_due(due)?;
        }
        Ok(())
    }

    fn fall_due(&mut self, due: Due) -> io::Result<()> {
        match due {
            Due::Forget(caller, request) => self.delete(&Key::Request(caller, request)),
            Due::Deadline(agent, effect) => self.time_out(CallName { agent, effect }),
            Due::Retry(call) => self.attempt(call),
            Due::Deliver(from, to) => self.deliver(from, to),
            Due::Trim(agent, list) => self.trim(agent, list),
            Due::Discard(agent, turn) => self.discard(agent, turn),
            Due::End(agent) => match state::find_living(self, agent)? {
                Some(_) => self.end(agent),
                None => Ok(()),
            },
            Due::Erase(agent) => self.erase(agent),
        }
    }
}
