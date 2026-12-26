//! The end of an agent. It takes no more from then on, its helpers end after it, its rows go after a
//! while, and its calls when their money is settled.

use std::io;

use crate::agent::{Agent, Stage};

use crate::call::Wait;
use crate::changes::{Changes, Rest};
use crate::ids::{AgentRef, CallName, EffectId, Millis, Name, Place, Time};
use crate::key::{Key, Part};
use crate::names::find_helper;
use crate::receipt::Fate;
use crate::rows::{Rows, read, walk_agent};
use crate::state;
use crate::task::{Due, Task};
use crate::tree::{self, made_by};

/// How often an ended agent is looked at again that has calls which aren't settled, or made what isn't
/// gone.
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
            let requests = self.take_requests(agent)?;
            self.settle_requests(&requests, Fate::PutAside)?;
            self.close_turn(agent)?;
        }
        self.give_up(agent)?;
        let keep = self.keep_until(head.boundary)?;
        let own: Vec<_> = made_by(self, agent).collect::<io::Result<_>>()?;
        for (_, boundary) in own {
            self.delete_boundary(boundary, keep)?;
        }
        for (name, helper) in self.helpers(agent)? {
            self.delete(&Key::Agent(agent, Part::Helper(name)))?;
            self.write(Key::Task(Task::Wake(self.now, Due::End(helper))), ())?;
        }
        if let Some(maker) = head.maker {
            self.leave_maker(&head.name, maker)?;
        }
        self.delete(&Key::Address(agent.id))?;
        self.count_agent(head.boundary, &head.program, |agents| agents - 1)?;
        if let Some(around) = tree::around(self, Place::Agent(agent))? {
            self.update_budgets(around, |budget| budget.agents -= 1)?;
        }
        self.update_agent(agent, |agent| {
            agent.stage = Stage::Ended;
            agent.held = None;
            agent.inside = 0;
        })?;
        self.erase_at(agent, keep)
    }

    fn helpers(&self, agent: AgentRef) -> io::Result<Vec<(Name, AgentRef)>> {
        let parts = Part::Helper(Name::default())..Part::Boundary(Name::default());
        let helpers = walk_agent(self, agent.rows(parts), |part| {
            if let Part::Helper(name) = part {
                Some(name)
            } else {
                None
            }
        });
        helpers.collect()
    }

    /// The name that its maker has for it is free again.
    fn leave_maker(&mut self, name: &Name, maker: AgentRef) -> io::Result<()> {
        if find_helper(self, maker, name)?.is_some() {
            self.delete(&Key::Agent(maker, Part::Helper(name.clone())))?;
            self.update_agent(maker, |maker: &mut Agent| maker.inside -= 1)?;
        }
        Ok(())
    }

    /// Deletes the rows of an ended agent, in several goes, and at last its head.
    pub(super) fn erase(&mut self, agent: AgentRef) -> io::Result<()> {
        // It may have been due twice.
        let Some(head) = read::<Agent>(self, &Key::Agent(agent, Part::Head))? else {
            return Ok(());
        };
        if head.inbox.events > 0 {
            self.give_up(agent)?;
            return self.erase_at(agent, self.now);
        }
        // Before these come the head and the calls.
        let rest = agent.rows_from(Part::Wait(EffectId::FIRST));
        if self.delete_some(&rest)? == Rest::Something {
            return self.erase_at(agent, self.now);
        }
        if self.take_doors(Place::Agent(agent))? == Rest::Something {
            return self.erase_at(agent, self.now);
        }
        if self.keep_until(head.boundary)? <= self.now {
            self.give_up_unknown(agent)?;
        }
        // What it made may have such calls too, and their money counts here.
        if head.made > 0 || state::agent(self, agent)?.calls > 0 {
            return self.erase_at(agent, self.now.after(UNSETTLED));
        }
        self.count_bytes()?;
        self.delete(&Key::Agent(agent, Part::Head))?;
        if let Some(maker) = head.maker {
            self.update_agent(maker, |maker| maker.made -= 1)?;
        }
        self.leave_boundary(head.boundary, Place::Agent(agent))
    }

    fn erase_at(&mut self, agent: AgentRef, time: Time) -> io::Result<()> {
        self.write(Key::Task(Task::Wake(time, Due::Erase(agent))), ())
    }
}
