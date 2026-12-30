//! Taking in what a worker returned for a step: all of it, or none and the turn fails.

use std::io;

use crate::agent::{Deed, OpenTurn, Reason, SavedStep, Stage, When};
use crate::call::Wait;
use crate::changes::Changes;
use crate::error::{Breach, Refusal, Result};
use crate::event::{Event, Queued, length};
use crate::ids::{AgentRef, CallName, EffectId, Micros, Name, Place, StepNumber, TurnNumber};
use crate::key::{Key, Part};
use crate::limits;
use crate::program::{next_code, times_rebuilt};
use crate::record::{Effect, Step, StepResult};
use crate::rows::{Row, Rows, walk_agent};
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
        if (step.turn, step.step) != head.next_step() || step.given.code != next_code(self, &head)?
        {
            return Err(Refusal::Stale.into());
        }
        let mut events = state::next_events(self, agent, &head)?;
        let given = usize::try_from(step.events).unwrap_or(usize::MAX);
        if given == 0 || given > events.len() {
            return Err(Refusal::WrongEvents.into());
        }
        events.truncate(given);
        if let Some(When::Later { .. }) = head.next {
            return Err(Refusal::NotYet.into());
        }
        self.use_time(agent)?;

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

    fn take_in(&mut self, step: Step, events: &[(Part, Queued)]) -> Result<(), Halt> {
        let agent = step.agent;
        let does_nothing = does_nothing(&step, events);
        let before = self.usage(Place::Agent(agent))?;
        self.begin_step(&step, events)?;
        let first = EffectId {
            turn: step.turn,
            step: step.step,
            place: 0,
        };
        match step.result {
            StepResult::Open(effects) => {
                let events: Vec<_> = events.iter().map(|(_, it)| it.event.clone()).collect();
                let saved = SavedStep {
                    given: step.given,
                    events,
                    deeds: self.carry_out(agent, first, effects)?,
                    digest: step.digest,
                };
                self.save(agent, (step.turn, step.step), saved)?;
                self.check_open(agent)?;
            }
            StepResult::Done { effects, reply } => {
                if length(&reply) > limits::VALUE {
                    return Err(Breach::TooLarge.into());
                }
                self.carry_out(agent, first, effects)?;
                self.finish_turn(agent, events, reply)?;
                if !does_nothing {
                    self.update_agent(agent, |agent| agent.failed = 0)?;
                }
            }
            StepResult::Failed(error) => return Err(Halt::Failed(Reason::Threw(cut(error)))),
        }
        match self.overgrown(Place::Agent(agent), &before)? {
            Some(level) => Err(Breach::NoRoom(level).into()),
            None => Ok(()),
        }
    }

    /// Opens the turn, if this is its first step, and uses up the events.
    fn begin_step(&mut self, step: &Step, events: &[(Part, Queued)]) -> io::Result<()> {
        self.take(step.agent, events)?;
        self.update_agent(step.agent, |agent| {
            let mut turn = match agent.stage {
                Stage::Open(turn) => turn,
                Stage::Idle | Stage::Ended => OpenTurn {
                    code: step.given.code,
                    rebuilt: 0,
                    step: step.step,
                    events: 0,
                    ran: Micros(0),
                    saved: 0,
                    written: 0,
                    requests: 0,
                    chain: 0,
                    receiving: None,
                    longest: None,
                },
            };
            turn.step = step.step;
            turn.ran = Micros(turn.ran.0.saturating_add(step.ran.0));
            turn.chain = turn.chain.max(longest_chain(events));
            agent.turn = step.turn;
            agent.stage = Stage::Open(turn);
        })
    }

    /// Saves a step of the open turn, and whose requests it took in.
    fn save(
        &mut self,
        agent: AgentRef,
        (turn, step): (TurnNumber, StepNumber),
        saved: SavedStep,
    ) -> io::Result<()> {
        let mut requests = 0;
        for (caller, id) in saved.events.iter().filter_map(Event::request) {
            self.write(Key::Agent(agent, Part::Taken(caller, id)), ())?;
            requests += 1;
        }
        let (key, row) = (Key::Agent(agent, Part::Step(turn, step)), Row::from(saved));
        let head = state::agent(self, agent)?;
        let rebuilt = times_rebuilt(self, &head)?;
        self.update_turn(agent, |turn| {
            turn.rebuilt = rebuilt;
            turn.requests += requests;
            turn.saved += key.bytes(&row);
        })?;
        self.write(key, row)
    }

    pub(super) fn update_turn(
        &mut self,
        agent: AgentRef,
        change: impl FnOnce(&mut OpenTurn),
    ) -> io::Result<()> {
        self.update_agent(agent, |agent| {
            if let Stage::Open(turn) = &mut agent.stage {
                change(turn);
            }
        })
    }

    fn carry_out(
        &mut self,
        agent: AgentRef,
        first: EffectId,
        effects: Vec<Effect>,
    ) -> Result<Vec<Deed>, Halt> {
        check(&effects)?;
        let written = effects.iter().map(Effect::written).sum::<u64>();
        self.update_turn(agent, |turn| turn.written += written)?;
        if let Stage::Open(turn) = state::agent(self, agent)?.stage
            && turn.written > limits::WRITES_IN_TURN
        {
            return Err(Breach::WritesTooMuch.into());
        }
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

    /// An open turn must have something to go on with, and must not be too long to run again.
    fn check_open(&self, agent: AgentRef) -> Result<(), Halt> {
        let head = state::agent(self, agent)?;
        let Stage::Open(turn) = head.stage else {
            return Ok(());
        };
        if turn.ran > limits::TURN {
            return Err(Breach::TurnTooLong.into());
        }
        if turn.saved > limits::STEPS_IN_TURN {
            return Err(Breach::TurnTooLarge.into());
        }
        if turn.requests > limits::REQUESTS_IN_TURN {
            return Err(Breach::TooManyRequests.into());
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
    pub(super) fn take(&mut self, agent: AgentRef, events: &[(Part, Queued)]) -> io::Result<()> {
        let is_open = matches!(state::agent(self, agent)?.stage, Stage::Open(_));
        for (part, queued) in events {
            if is_open {
                self.delete(&Key::Agent(agent, part.clone()))?;
            } else {
                self.leave_inbox(agent, part, &queued.event)?;
            }
        }
        let count = u32::try_from(events.len()).expect("a step has few events");
        self.update_agent(agent, |agent| match &mut agent.stage {
            Stage::Open(turn) => turn.events -= count,
            Stage::Idle | Stage::Ended => agent.alone = agent.alone.saturating_sub(count),
        })
    }
}

/// Whether a turn only takes in what earlier ones left open. It is done even if the code fails whenever
/// it has something to do, so it says nothing about that.
fn does_nothing(step: &Step, events: &[(Part, Queued)]) -> bool {
    let is_leftover = |(_, it): &(Part, Queued)| matches!(it.event, Event::Resolved { .. });
    let asks_nothing =
        matches!(&step.result, StepResult::Done { effects, .. } if effects.is_empty());
    step.step.0 == 1 && asks_nothing && events.iter().all(is_leftover)
}

/// The checks that need no state.
fn check(effects: &[Effect]) -> Result<(), Breach> {
    let bytes: u64 = effects.iter().map(Effect::bytes).sum();
    if effects.len() > limits::EFFECTS_IN_STEP || bytes > limits::EFFECT_BYTES_IN_STEP {
        return Err(Breach::TooManyEffects);
    }
    for effect in effects {
        if effect.name().is_some_and(|name| !name.is_proper()) {
            return Err(Breach::BadName);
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
            | Effect::Hand { .. }
            | Effect::TakeBack { .. }
            | Effect::End
            | Effect::EndHelper { .. } => (limits::VALUE, 0),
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

pub(super) fn longest_chain(events: &[(Part, Queued)]) -> u16 {
    events.iter().map(|(_, it)| it.chain).max().unwrap_or(0)
}

fn cut(mut error: String) -> String {
    error.truncate(error.floor_char_boundary(limits::REASON));
    error
}
