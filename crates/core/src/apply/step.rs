//! Taking in what a worker returned for a step: all of it, or none and the turn fails.

use std::io;

use crate::agent::{Deed, OpenTurn, Reason, SavedStep, Stage};
use crate::call::Wait;
use crate::changes::Changes;
use crate::error::{Breach, Refusal, Result};
use crate::event::{Queued, length};
use crate::ids::{AgentRef, CallName, EffectId, Micros, Name, Place};
use crate::key::{Key, Part};
use crate::limits;
use crate::record::{Effect, Step, StepResult};
use crate::rows::{Rows, walk_agent};
use crate::state;
use crate::tree;

/// Why a step is not taken in.
pub(super) enum Halt {
    /// It is the code's fault, and its turn fails.
    Failed(Reason),
    Rows(io::Error),
}

impl From<Breach> for Halt {
    fn from(breach: Breach) -> Self {
        Self::Failed(Reason::Broke(breach))
    }
}

impl From<io::Error> for Halt {
    fn from(error: io::Error) -> Self {
        Self::Rows(error)
    }
}

impl Changes<'_> {
    pub(super) fn step(&mut self, step: Step) -> Result<()> {
        let agent = step.agent;
        let head = state::living(self, agent)?;
        if head.held.is_some() {
            return Err(Refusal::Held.into());
        }
        if !tree::is_running(self, head.boundary)? {
            return Err(Refusal::Stopped.into());
        }
        if (step.turn, step.step) != head.next_step() || step.given.code != head.next_code() {
            return Err(Refusal::Stale.into());
        }
        let mut events = state::next_events(self, agent, &head)?;
        let given = usize::try_from(step.events).unwrap_or(usize::MAX);
        if given == 0 || given > events.len() {
            return Err(Refusal::WrongEvents.into());
        }
        events.truncate(given);

        let turn = step.turn;
        let untouched = self.clone();
        match self.take_in(step, &events) {
            Ok(()) => Ok(()),
            Err(Halt::Failed(reason)) => {
                *self = untouched;
                Ok(self.fail_step(agent, turn, events, reason)?)
            }
            Err(Halt::Rows(error)) => Err(error.into()),
        }
    }

    fn take_in(&mut self, step: Step, events: &[(u64, Queued)]) -> Result<(), Halt> {
        let agent = step.agent;
        let before = self.usage(Place::Agent(agent))?;
        self.begin_step(&step, events)?;
        let first = EffectId {
            turn: step.turn,
            step: step.step,
            place: 0,
        };
        match step.result {
            StepResult::Open(effects) => {
                let saved = SavedStep {
                    given: step.given,
                    events: events.iter().map(|(_, it)| it.event.clone()).collect(),
                    deeds: self.carry_out(agent, first, effects)?,
                    digest: step.digest,
                };
                self.write(Key::Agent(agent, Part::Step(step.turn, step.step)), saved)?;
                self.check_open(agent)?;
            }
            StepResult::Done { effects, reply } => {
                if length(&reply) > limits::VALUE {
                    return Err(Breach::TooLarge.into());
                }
                self.carry_out(agent, first, effects)?;
                self.finish_turn(agent, events, reply)?;
            }
            StepResult::Failed(error) => return Err(Halt::Failed(Reason::Threw(cut(error)))),
        }
        match self.overgrown(Place::Agent(agent), &before)? {
            Some(level) => Err(Breach::NoRoom(level).into()),
            None => Ok(()),
        }
    }

    /// Opens the turn, if this is its first step, and uses up the events.
    fn begin_step(&mut self, step: &Step, events: &[(u64, Queued)]) -> io::Result<()> {
        self.take(step.agent, events)?;
        self.update_agent(step.agent, |agent| {
            let mut turn = match agent.stage {
                Stage::Open(turn) => turn,
                Stage::Idle | Stage::Ended => OpenTurn {
                    code: step.given.code,
                    step: step.step,
                    events: 0,
                    ran: Micros(0),
                    chain: 0,
                    receiving: None,
                },
            };
            turn.step = step.step;
            turn.ran = Micros(turn.ran.0.saturating_add(step.ran.0));
            turn.chain = turn.chain.max(longest_chain(events));
            agent.turn = step.turn;
            agent.stage = Stage::Open(turn);
        })
    }

    fn carry_out(
        &mut self,
        agent: AgentRef,
        first: EffectId,
        effects: Vec<Effect>,
    ) -> Result<Vec<Deed>, Halt> {
        check(&effects)?;
        let mut deeds = Vec::new();
        for (place, effect) in (0..).zip(effects) {
            let effect_id = EffectId { place, ..first };
            let name = CallName {
                agent,
                effect: effect_id,
            };
            deeds.extend(self.effect(name, effect)?);
        }
        Ok(deeds)
    }

    /// An open turn must have something to go on with, and must not have run too long.
    fn check_open(&self, agent: AgentRef) -> Result<(), Halt> {
        let head = state::agent(self, agent)?;
        let Stage::Open(turn) = head.stage else {
            return Ok(());
        };
        if turn.ran > limits::TURN {
            return Err(Breach::TurnTooLong.into());
        }
        let first = EffectId::first_of(head.turn);
        let parts = Part::Wait(first)..Part::Tag(Name::default());
        let waits = walk_agent::<_, Wait, _>(self, agent.rows(parts), |_| Some(()));
        if turn.events == 0 && waits.take(1).count() == 0 {
            return Err(Breach::NeverWakes.into());
        }
        Ok(())
    }

    /// Takes these events, which are its next ones, away from an agent.
    pub(super) fn take(&mut self, agent: AgentRef, events: &[(u64, Queued)]) -> io::Result<()> {
        let is_open = matches!(state::agent(self, agent)?.stage, Stage::Open(_));
        for (number, queued) in events {
            if is_open {
                self.delete(&Key::Agent(agent, Part::Event(*number)))?;
            } else {
                self.leave_inbox(agent, *number, &queued.event)?;
            }
        }
        let count = u32::try_from(events.len()).expect("a step has few events");
        self.update_agent(agent, |agent| match &mut agent.stage {
            Stage::Open(turn) => turn.events -= count,
            Stage::Idle | Stage::Ended => agent.alone = agent.alone.saturating_sub(count),
        })
    }
}

/// The checks that need no state.
fn check(effects: &[Effect]) -> Result<(), Breach> {
    let bytes: u64 = effects.iter().map(Effect::bytes).sum();
    if effects.len() > limits::EFFECTS_IN_STEP || bytes > limits::EFFECT_BYTES_IN_STEP {
        return Err(Breach::TooManyEffects);
    }
    for effect in effects {
        if effect
            .name()
            .is_some_and(|name| name.0.len() > limits::NAME)
        {
            return Err(Breach::NameTooLong);
        }
        let (most, room) = match effect {
            Effect::Call(_) => (limits::EFFECT_BYTES_IN_STEP, 0),
            Effect::Ask { room, .. } => (limits::VALUE, *room),
            Effect::Set { .. }
            | Effect::Delete { .. }
            | Effect::Append { .. }
            | Effect::Cut { .. }
            | Effect::Timer { .. }
            | Effect::Receive { .. }
            | Effect::Cancel { .. }
            | Effect::Send { .. }
            | Effect::Make { .. }
            | Effect::MakeBoundary { .. }
            | Effect::DeleteBoundary { .. }
            | Effect::Lock { .. }
            | Effect::End { .. } => (limits::VALUE, 0),
        };
        if effect.bytes() > most {
            return Err(Breach::TooLarge);
        }
        if room > limits::ANSWER {
            return Err(Breach::AnswerTooLarge);
        }
    }
    Ok(())
}

pub(super) fn longest_chain(events: &[(u64, Queued)]) -> u16 {
    events.iter().map(|(_, it)| it.chain).max().unwrap_or(0)
}

fn cut(mut error: String) -> String {
    error.truncate(error.floor_char_boundary(limits::REASON));
    error
}
