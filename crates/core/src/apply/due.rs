//! What time brings.

use std::io;

use crate::changes::Changes;
use crate::ids::CallName;
use crate::key::Key;
use crate::limits;
use crate::rows::Rows;
use crate::state;
use crate::task::{Due, Task, dues};

impl Changes<'_> {
    /// Does what is due, the earliest first. What becomes due meanwhile comes after that.
    pub(super) fn tick(&mut self) -> io::Result<()> {
        let mut left = limits::DUE_IN_TICK;
        while left > 0 {
            // Looking for the first one again and again would take longer than doing them.
            let now = self.now;
            let due = dues(self).take_while(|due| !matches!(due, Ok((time, _)) if *time > now));
            let due: Vec<_> = due.take(left).collect::<io::Result<_>>()?;
            if due.is_empty() {
                break;
            }
            left -= due.len();
            for (time, due) in due {
                if self.effort >= limits::BYTES_AT_ONCE {
                    return Ok(());
                }
                let task = Key::Task(Task::Wake(time, due.clone()));
                // An earlier one may have made it needless.
                if self.get(&task)?.is_some() {
                    self.delete(&task)?;
                    self.fall_due(due)?;
                    self.plan_steps()?;
                }
            }
        }
        Ok(())
    }

    fn fall_due(&mut self, due: Due) -> io::Result<()> {
        match due {
            Due::Forget(caller, request) => self.delete(&Key::Request(caller, request)),
            Due::Deadline(agent, effect) => self.time_out(CallName { agent, effect }),
            Due::Retry(call) => self.retry(call),
            Due::Step(agent) => self.ask_on(agent),
            Due::Deliver(from, to) => self.deliver(from, to),
            Due::Trim(agent, list) => self.trim(agent, list),
            Due::Discard(agent, turn) => self.discard(agent, turn),
            Due::End(agent) => match state::find_living(self, agent)? {
                Some(_) => self.end(agent),
                None => Ok(()),
            },
            Due::GiveUp(agent) => self.give_up(agent),
            Due::DropReply(agent, turn) => self.drop_reply(agent, turn),
            Due::DropVersion(boundary, code) => self.drop_version(boundary, code),
            Due::Clear(boundary, first) => self.clear(boundary, first),
            Due::Erase(agent) => self.erase(agent),
        }
    }
}
