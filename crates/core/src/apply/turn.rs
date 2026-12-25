//! The end of a turn: done, or failed and put aside.

use std::io;

use crate::agent::{Agent, Failure, Held, Reason, Stage};
use crate::changes::Changes;
use crate::error::{Refusal, Result};
use crate::event::{Body, Outgoing, Queued};
use crate::ids::{AgentRef, CallName, StepNumber, TurnNumber};
use crate::key::{Key, Part};
use crate::limits;
use crate::receipt::Fate;
use crate::record::HoldCause;
use crate::rows::{Rows, walk_agent};
use crate::state;
use crate::task::{Due, Task};

use super::step::longest_chain;

impl Changes<'_> {
    /// The turn is done with the step that had these events.
    pub(super) fn finish_turn(
        &mut self,
        agent: AgentRef,
        events: &[(u64, Queued)],
        reply: Vec<u8>,
    ) -> io::Result<()> {
        self.publish(agent)?;
        let turn = state::agent(self, agent)?.turn;
        let mut requests = self.requests_of(agent, turn)?;
        requests.extend(events.iter().filter_map(|(_, it)| it.event.request()));
        self.reply((agent, turn), &requests, reply)?;
        self.delete_steps(agent, turn, usize::MAX)?;
        self.close_turn(agent)?;
        self.update_agent(agent, |agent| agent.failed = 0)
    }

    /// The step that had these events failed, and with it its turn.
    ///
    /// If it was the first step nothing had gone out, so events that came together are tried again
    /// one at a time. In every other case they are put aside.
    pub(super) fn fail_step(
        &mut self,
        agent: AgentRef,
        turn: TurnNumber,
        events: Vec<(u64, Queued)>,
        reason: Reason,
    ) -> io::Result<()> {
        let is_first = state::agent(self, agent)?.stage == Stage::Idle;
        if is_first && events.len() > 1 {
            let together = u32::try_from(events.len()).expect("a step has few events");
            self.update_agent(agent, |agent| {
                agent.turn = turn;
                agent.alone = together;
            })?;
        } else {
            self.put_aside(agent, turn, events, reason)?;
        }
        self.update_agent(agent, |agent| {
            agent.failed += 1;
            if agent.failed >= limits::FAILED_TURNS {
                agent.held = Some(Held::FailedTurns);
            }
        })
    }

    /// Ends a turn as failed: its writes go, what it did stays, and these next events of it are kept
    /// with the reason.
    fn put_aside(
        &mut self,
        agent: AgentRef,
        turn: TurnNumber,
        events: Vec<(u64, Queued)>,
        reason: Reason,
    ) -> io::Result<()> {
        let head = state::agent(self, agent)?;
        let mut chain = longest_chain(&events);
        self.take(agent, &events)?;
        let mut requests: Vec<_> = events
            .iter()
            .filter_map(|(_, it)| it.event.request())
            .collect();
        if let Stage::Open(open) = head.stage {
            requests.extend(self.requests_of(agent, turn)?);
            chain = chain.max(open.chain);
            self.unwrite(agent)?;
            self.close_turn(agent)?;
        }
        self.update_agent(agent, |agent| agent.turn = turn)?;
        let fate = match reason {
            Reason::Ended => Fate::PutAside,
            Reason::Threw(_) | Reason::Broke(_) => Fate::Failed(agent, turn),
        };
        self.settle_requests(&requests, fate)?;
        let events = events.into_iter().map(|(_, it)| it.event).collect();
        let failure = Failure { reason, events };
        self.write(Key::Agent(agent, Part::Failure(turn)), failure)?;
        let discard = Due::Discard(agent, turn);
        let time = self.now.after(limits::HISTORY);
        self.write(Key::Task(Task::Wake(time, discard)), ())?;
        let Some(maker) = head.maker else {
            return Ok(());
        };
        let word = Outgoing {
            turn,
            chain: chain.saturating_add(1),
            body: Body::HelperFailed(turn),
        };
        self.post(agent, maker, word)
    }

    /// Closes the open turn. Events that it hasn't seen go to the next one, and what it waits for
    /// goes on, but for its wait for a message.
    pub(super) fn close_turn(&mut self, agent: AgentRef) -> io::Result<()> {
        let Stage::Open(turn) = state::agent(self, agent)?.stage else {
            return Ok(());
        };
        if let Some(effect) = turn.receiving {
            self.close_wait(CallName { agent, effect })?;
        }
        let parts = Part::Event(0)..Part::Event(u64::MAX);
        let events = walk_agent(self, agent.rows(parts), |part| {
            if let Part::Event(number) = part {
                Some(number)
            } else {
                None
            }
        });
        let events: Vec<(u64, Queued)> = events.collect::<io::Result<_>>()?;
        for (number, queued) in events {
            self.delete(&Key::Agent(agent, Part::Event(number)))?;
            self.write(Key::Agent(agent, Part::Inbox(number)), queued)?;
        }
        self.update_agent(agent, |agent| {
            agent.stage = Stage::Idle;
            agent.inbox.events += turn.events;
        })
    }

    /// Forgets a failed turn. A long one takes several goes.
    pub(super) fn discard(&mut self, agent: AgentRef, turn: TurnNumber) -> io::Result<()> {
        if self.delete_steps(agent, turn, limits::ROWS_AT_ONCE)? == limits::ROWS_AT_ONCE {
            let discard = Due::Discard(agent, turn);
            return self.write(Key::Task(Task::Wake(self.now, discard)), ());
        }
        self.delete(&Key::Agent(agent, Part::Failure(turn)))
    }

    fn delete_steps(
        &mut self,
        agent: AgentRef,
        turn: TurnNumber,
        most: usize,
    ) -> io::Result<usize> {
        self.delete_all(&agent.rows(Part::steps(turn)), most)
    }

    /// The step that comes next can't be run.
    pub(super) fn stop_at(
        &mut self,
        agent: AgentRef,
        step: (TurnNumber, StepNumber),
        cause: HoldCause,
    ) -> Result<()> {
        if state::living(self, agent)?.next_step() != step {
            return Err(Refusal::Stale.into());
        }
        let held = match cause {
            HoldCause::Crashed => Held::Crashed,
            HoldCause::Diverged => Held::Diverged,
        };
        self.hold(agent, held)
    }

    pub(super) fn hold(&mut self, agent: AgentRef, held: Held) -> Result<()> {
        if state::agent(self, agent)?.held.is_some() {
            return Err(Refusal::Held.into());
        }
        Ok(self.update_agent(agent, |agent| agent.held = Some(held))?)
    }

    pub(super) fn resume(&mut self, agent: AgentRef) -> Result<()> {
        if state::agent(self, agent)?.held.is_none() {
            return Err(Refusal::NotHeld.into());
        }
        Ok(self.update_agent(agent, |agent| {
            agent.held = None;
            agent.failed = 0;
        })?)
    }

    /// A person ends the open turn, or the one that the first event would begin. An agent that is
    /// held stays so.
    pub(super) fn end_turn(
        &mut self,
        agent: AgentRef,
        head: &Agent,
        turn: TurnNumber,
    ) -> Result<()> {
        if head.next_step().0 != turn {
            return Err(Refusal::Stale.into());
        }
        let mut events = Vec::new();
        if head.stage == Stage::Idle {
            events = state::next_events(self, agent, head)?;
            events.truncate(1);
            if events.is_empty() {
                return Err(Refusal::Stale.into());
            }
        }
        Ok(self.put_aside(agent, turn, events, Reason::Ended)?)
    }
}
