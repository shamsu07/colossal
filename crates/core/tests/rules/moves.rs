//! What can happen next in a world, and what can go wrong.

use colossal_core::testing::{Deed, crowded};
use colossal_core::{
    AgentRef, Attempt, BoundaryId, CallName, CallState, Key, Life, Millis, Part, Row, Section,
    Sending, Stage, Task, Verdict, WaitOn, tasks,
};

use crate::world::World;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Move {
    /// The leader runs an agent's next step.
    Run(AgentRef),
    /// The step is saved.
    Save(AgentRef),
    Claim(Attempt),
    Submit(Attempt, Deed),
    /// What a gateway learnt is saved.
    Settle(Attempt),
    /// A leader reports an attempt that isn't its own.
    Recover(Attempt),
    LookUp(Attempt),
    /// A person answers a question.
    Answer(CallName),
    /// A person says whether a call may go out.
    Decide(CallName, Verdict),
    /// Time goes on to the next thing that is due.
    Tick,
    Resume(AgentRef),
    /// Someone lifts the limits of an agent.
    Lift(AgentRef),
    /// Someone resumes a boundary.
    Unpause(BoundaryId),
    /// A frozen gateway ends at last.
    Thaw(Attempt),

    /// The leader dies, and with it everything that isn't saved.
    Crash,
    /// The leader is taken for dead, but its gateway lives on.
    Freeze,
    /// The last record comes again.
    Repeat,
    /// The step throws.
    Throw(AgentRef),
    /// The step ends its worker, twice.
    Kill(AgentRef),
    EndTurn(AgentRef),
    End(AgentRef),
    Hold(AgentRef),
}

impl World {
    /// Everything that happens by itself, time apart.
    pub(crate) fn moves(&self) -> Vec<Move> {
        let mut moves: Vec<Move> = self
            .running
            .keys()
            .map(|agent| Move::Save(*agent))
            .collect();
        for task in tasks(&self.state) {
            match task.unwrap() {
                Task::Step(agent)
                | Task::Claim(Attempt {
                    call: CallName { agent, .. },
                    ..
                }) if !self.is_running(agent) => {}
                Task::Step(agent) if !self.running.contains_key(&agent) => {
                    moves.push(Move::Run(agent));
                }
                Task::Claim(attempt) => moves.push(Move::Claim(attempt)),
                Task::Send(attempt) | Task::Stop(attempt) if self.is_gone(attempt) => {
                    moves.push(Move::Recover(attempt));
                }
                Task::Wake(time, _) if time <= self.time => {
                    moves.push(Move::Tick);
                    break;
                }
                _ => {}
            }
        }
        for (attempt, flight) in &self.flights {
            moves.push(match flight.evidence {
                Some(_) => Move::Settle(*attempt),
                None => Move::Submit(*attempt, Deed::Answers),
            });
        }
        moves.extend(self.frozen.keys().map(|attempt| Move::Thaw(*attempt)));
        moves
    }

    /// What happens when nothing else does: people look after what is left, and else time goes on.
    pub(crate) fn late_moves(&self) -> Vec<Move> {
        let mut moves = Vec::new();
        for (key, row) in &self.state {
            match (key, row) {
                (Key::Agent(agent, Part::Call(effect)), Row::Call(call)) => {
                    let (agent, effect) = (*agent, *effect);
                    let name = CallName { agent, effect };
                    if matches!(call.state, CallState::Unknown { .. }) {
                        let number = call.attempt;
                        moves.push(Move::LookUp(Attempt { call: name, number }));
                    }
                    if call.state == CallState::Asking {
                        let lasts = Millis(600_000);
                        moves.push(Move::Decide(name, Verdict::Yes { lasts }));
                    }
                }
                (Key::Agent(agent, Part::Wait(effect)), Row::Wait(wait)) => {
                    if matches!(wait.on, WaitOn::Person) {
                        moves.push(Move::Answer(CallName {
                            agent: *agent,
                            effect: *effect,
                        }));
                    }
                }
                (Key::Boundary(id, Section::Head), Row::Boundary(boundary))
                    if boundary.life == Life::Paused =>
                {
                    moves.push(Move::Unpause(*id));
                }
                (Key::Agent(agent, Part::Head), Row::Agent(head)) if head.held.is_some() => {
                    moves.push(Move::Resume(*agent));
                }
                _ => {}
            }
        }
        moves.extend(crowded(&self.state).into_iter().map(Move::Lift));
        if moves.is_empty() && self.next_due().is_some() {
            moves.push(Move::Tick);
        }
        moves
    }

    /// What can go wrong now.
    pub(crate) fn faults(&self) -> Vec<Move> {
        let mut faults = vec![Move::Crash, Move::Repeat];
        if !self.flights.is_empty() {
            faults.push(Move::Freeze);
        }
        for (attempt, flight) in self.flights.iter().chain(&self.frozen) {
            if flight.evidence.is_none() {
                let submit = |deed| Move::Submit(*attempt, deed);
                faults.extend(Deed::FAULTS.map(submit));
                if self.frozen.contains_key(attempt) {
                    faults.push(submit(Deed::Answers));
                }
            }
        }
        for (name, call) in self.open_calls() {
            if call.state == CallState::Asking {
                let short = Verdict::Yes { lasts: Millis(1) };
                faults.extend([Verdict::No, short].map(|it| Move::Decide(name, it)));
            }
        }
        let running = self.running.keys();
        faults.extend(running.flat_map(|agent| [Move::Throw(*agent), Move::Kill(*agent)]));
        for agent in self.living() {
            let head = self.head(agent);
            if head.held.is_none() {
                faults.push(Move::Hold(agent));
            }
            if matches!(head.stage, Stage::Open(_)) || head.inbox.events > 0 {
                faults.push(Move::EndTurn(agent));
            }
            faults.push(Move::End(agent));
        }
        if self.next_due().is_some() {
            faults.push(Move::Tick);
        }
        faults
    }

    /// Whether the sender of an attempt can surely send no more. For an attempt that may repeat,
    /// nobody has to know.
    fn is_gone(&self, attempt: Attempt) -> bool {
        let call = self.call(attempt.call);
        let is_once = call.is_some_and(|call| call.terms.sending == Sending::Once);
        let may_send = is_once && self.frozen.contains_key(&attempt);
        !may_send && !self.flights.contains_key(&attempt)
    }
}
