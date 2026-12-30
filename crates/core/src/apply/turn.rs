//! The end of a turn: done, or failed and put aside.

use std::io;

use crate::agent::{Agent, Failure, Held, Reason, Stage};
use crate::changes::{Changes, Rest};
use crate::error::{Refusal, Result};
use crate::event::{Body, Outgoing, Queued, Recipient};
use crate::ids::{AgentRef, CallName, StepNumber, TurnNumber};
use crate::key::{Key, Part};
use crate::limits;
use crate::program::{is_outdated, times_rebuilt};
use crate::receipt::Fate;
use crate::record::StuckCause;
use crate::rows::Rows;
use crate::state;
use crate::task::{Due, Task};

use super::step::{Halt, longest_chain};

impl Changes<'_> {
    /// The turn is done with the step that had these events.
    pub(super) fn finish_turn(
        &mut self,
        agent: AgentRef,
        events: &[(Part, Queued)],
        reply: Vec<u8>,
    ) -> Result<(), Halt> {
        self.publish(agent)?;
        let head = state::agent(self, agent)?;
        let mut requests = self.take_requests(agent)?;
        requests.extend(events.iter().filter_map(|(_, it)| it.event.request()));
        self.reply((agent, head.turn), &requests, reply)?;
        if let Stage::Open(open) = head.stage {
            // Reading them all would keep every other agent waiting.
            let steps = (1..open.step.0).map(|step| Part::Step(head.turn, StepNumber(step)));
            self.delete_unread(steps.map(|part| Key::Agent(agent, part)), open.saved);
        }
        Ok(self.close_turn(agent)?)
    }

    /// The step that had these events failed, and with it its turn.
    ///
    /// If it was the first step nothing had gone out, so events that came together are tried again
    /// one at a time. In every other case they are put aside.
    pub(super) fn fail_step(
        &mut self,
        agent: AgentRef,
        turn: TurnNumber,
        events: Vec<(Part, Queued)>,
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
        events: Vec<(Part, Queued)>,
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
            requests.extend(self.take_requests(agent)?);
            chain = chain.max(open.chain);
            self.unwrite(agent)?;
            self.close_turn(agent)?;
        }
        self.update_agent(agent, |agent| agent.turn = turn)?;
        let fate = match reason {
            Reason::Ended => Fate::PutAside,
            Reason::Threw(_) | Reason::Broke(_) | Reason::Outdated | Reason::OtherEngine => {
                Fate::Failed(agent, turn)
            }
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
            sent: self.now,
            turn,
            chain: chain.saturating_add(1),
            to: Recipient::Agent(maker.id),
            body: Body::HelperFailed(turn),
        };
        self.post(agent, maker, word)
    }

    /// Closes the open turn. Events that it hasn't seen are now for the next one, and what it waits for
    /// goes on, but for its wait for a message.
    pub(super) fn close_turn(&mut self, agent: AgentRef) -> io::Result<()> {
        let Stage::Open(turn) = state::agent(self, agent)?.stage else {
            return Ok(());
        };
        if let Some(effect) = turn.receiving {
            self.close_wait(CallName { agent, effect })?;
        }
        self.forget_longest(agent)?;
        self.update_agent(agent, |agent| {
            agent.stage = Stage::Idle;
            agent.inbox.events += turn.events;
        })
    }

    /// Forgets a failed turn. A long one takes several goes.
    pub(super) fn discard(&mut self, agent: AgentRef, turn: TurnNumber) -> io::Result<()> {
        if self.delete_some(&agent.rows(Part::steps(turn)))? == Rest::Something {
            let discard = Due::Discard(agent, turn);
            return self.write(Key::Task(Task::Wake(self.now, discard)), ());
        }
        self.delete(&Key::Agent(agent, Part::Failure(turn)))
    }

    /// The step that comes next can't be run, and what is done about it follows from the cause.
    pub(super) fn stop_at(
        &mut self,
        agent: AgentRef,
        step: (TurnNumber, StepNumber),
        cause: StuckCause,
    ) -> Result<()> {
        let head = state::living(self, agent)?;
        if head.next_step() != step {
            return Err(Refusal::Stale.into());
        }
        let held = match cause {
            StuckCause::Crashed => Held::Crashed,
            StuckCause::NotLoaded => Held::NotLoaded,
            StuckCause::Diverged => {
                let rebuilt = times_rebuilt(self, &head)?;
                if matches!(head.stage, Stage::Open(turn) if turn.rebuilt != rebuilt) {
                    return Ok(self.put_aside(agent, step.0, Vec::new(), Reason::OtherEngine)?);
                }
                Held::Diverged
            }
            StuckCause::Outdated => {
                if !is_outdated(self, &head)? {
                    return Err(Refusal::Stale.into());
                }
                return Ok(self.put_aside(agent, step.0, Vec::new(), Reason::Outdated)?);
            }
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
