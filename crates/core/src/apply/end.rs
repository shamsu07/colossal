//! The end of an agent. It takes no more from then on, its helpers end after it, its rows go after a
//! while, and its calls when their money is settled.

use std::io;

use crate::agent::{Agent, Stage};
use crate::boundary::Boundary;
use crate::call::Wait;
use crate::changes::Changes;
use crate::ids::{AgentRef, CallName, EffectId, Millis, Name, TurnNumber};
use crate::key::{Key, Part, Section};
use crate::limits;
use crate::receipt::Fate;
use crate::rows::{Rows, read, walk_agent};
use crate::state;
use crate::task::{Due, Task};

/// How often an ended agent is looked at again whose calls aren't settled.
const UNSETTLED: Millis = Millis(3_600_000);

impl Changes<'_> {
    /// Ends a living agent.
    pub(super) fn end(&mut self, agent: AgentRef) -> io::Result<()> {
        let head = state::agent(self, agent)?;
        let parts = Part::Wait(EffectId::FIRST)..Part::Tag(Name::default());
        let waits = walk_agent(self, agent.rows(parts), |part| {
            if let Part::Wait(effect) = part {
                Some(effect)
            } else {
                None
            }
        });
        let waits: Vec<(EffectId, Wait)> = waits.collect::<io::Result<_>>()?;
        for (effect, _) in waits {
            self.drop_wait(CallName { agent, effect })?;
        }
        if let Stage::Open(_) = head.stage {
            let requests = self.requests_of(agent, head.turn)?;
            self.settle_requests(&requests, Fate::PutAside)?;
            self.close_turn(agent)?;
        }
        self.give_up(agent, 0)?;
        for helper in self.helpers(agent)? {
            self.delete(&Key::Agent(agent, Part::Helper(helper)))?;
            self.write(Key::Task(Task::Wake(self.now, Due::End(helper))), ())?;
        }
        if let Some(maker) = head.maker {
            self.leave_maker(agent, maker)?;
        }
        self.delete(&Key::Address(agent.id))?;
        for (level, _) in state::levels(self, head.boundary)? {
            self.update(
                Key::Boundary(level, Section::Head),
                |boundary: &mut Boundary| {
                    boundary.agents -= 1;
                },
            )?;
        }
        self.update_agent(agent, |agent| {
            agent.stage = Stage::Ended;
            agent.held = None;
            agent.helpers = 0;
        })?;
        let time = self.now.after(limits::HISTORY);
        self.write(Key::Task(Task::Wake(time, Due::Erase(agent))), ())
    }

    fn helpers(&self, agent: AgentRef) -> io::Result<Vec<AgentRef>> {
        let parts = Part::Helper(AgentRef::FIRST)..Part::steps(TurnNumber(0)).start;
        walk_agent(self, agent.rows(parts), |part| {
            if let Part::Helper(helper) = part {
                Some(helper)
            } else {
                None
            }
        })
        .map(|row| row.map(|(helper, ())| helper))
        .collect()
    }

    fn leave_maker(&mut self, agent: AgentRef, maker: AgentRef) -> io::Result<()> {
        let key = Key::Agent(maker, Part::Helper(agent));
        if read(self, &key)? == Some(()) {
            self.delete(&key)?;
            self.update_agent(maker, |maker: &mut Agent| maker.helpers -= 1)?;
        }
        Ok(())
    }

    /// Deletes the rows of an ended agent, in several goes, and at last its head.
    pub(super) fn erase(&mut self, agent: AgentRef) -> io::Result<()> {
        // Before these come the head and the calls.
        let rest = agent.rows_from(Part::Wait(EffectId::FIRST));
        let deleted = self.delete_all(&rest, limits::ROWS_AT_ONCE)?;
        let again = if deleted == limits::ROWS_AT_ONCE {
            self.now
        } else if state::agent(self, agent)?.calls > 0 {
            self.now.after(UNSETTLED)
        } else {
            self.count_bytes()?;
            return self.delete(&Key::Agent(agent, Part::Head));
        };
        self.write(Key::Task(Task::Wake(again, Due::Erase(agent))), ())
    }
}
