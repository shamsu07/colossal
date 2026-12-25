//! Calls: one attempt after the other, each with money of its own.
//!
//! ```text
//!            +------------- Failed, or Lost with money left ------------+
//!            v                                                          |
//!         Paused --repeat, keyed--> Sent -------------------------------+--> gone
//!            |
//!            +-----once--> Ready --Claim--> Claimed --Lost--> Unknown -----> gone
//! ```
//!
//! A call goes when an attempt is answered or can't be repeated. If its wait ended first, it goes as
//! soon as nothing is out. What a lost attempt may have cost counts as spent, since nobody can tell
//! better.

use std::io;

use crate::agent::Agent;
use crate::call::{Call, CallState, Evidence, Sending, Terms};
use crate::changes::Changes;
use crate::error::{Breach, Refusal, Result};
use crate::event::{Outcome, length};
use crate::ids::{Attempt, CallName, GatewayId, Money, Time};
use crate::key::{Key, Part};
use crate::limits;
use crate::rows::{Rows, read, read_known};
use crate::state;

use super::step::Halt;

impl Changes<'_> {
    /// Makes the call that an open wait is for, and its first attempt if there is money and room.
    pub(super) fn call(
        &mut self,
        name: CallName,
        request: Vec<u8>,
        terms: Terms,
    ) -> Result<(), Halt> {
        if state::agent(self, name.agent)?.calls >= limits::WAITS {
            return Err(Breach::TooManyWaits.into());
        }
        self.update_agent(name.agent, |agent| agent.calls += 1)?;
        self.write(Key::Agent(name.agent, Part::Request(name.effect)), request)?;
        let call = Call {
            terms,
            attempt: 0,
            wanted: true,
            was_lost: false,
            state: CallState::Paused { until: self.now },
        };
        self.write(row(name), call)?;
        Ok(self.attempt(name)?)
    }

    /// Sets room and money aside for the next attempt. Without room the call waits, without money it
    /// ends.
    pub(super) fn attempt(&mut self, name: CallName) -> io::Result<()> {
        let mut call: Call = read_known(self, &row(name))?;
        if !self.set_room_aside(name, call.terms.room)? {
            call.state = CallState::Paused {
                until: self.now.after(limits::NO_ROOM),
            };
            return self.store_call(name, call);
        }
        let boundary = state::agent(self, name.agent)?.boundary;
        if let Some(short) = self.shortage(boundary, call.terms.worst)? {
            return self.end_call(name, Outcome::NoMoney(short));
        }
        self.set_money_aside(boundary, call.terms.worst)?;
        call.attempt += 1;
        call.state = match call.terms.sending {
            Sending::Once => CallState::Ready { since: self.now },
            Sending::Repeat | Sending::Keyed => CallState::Sent { since: self.now },
        };
        self.store_call(name, call)
    }

    /// Lets one gateway send a `once` call.
    pub(super) fn claim(&mut self, attempt: Attempt, gateway: GatewayId) -> Result<()> {
        let mut call = self.last_attempt(attempt)?;
        let CallState::Ready { since } = call.state else {
            return Err(Refusal::WrongState.into());
        };
        call.state = CallState::Claimed { since, gateway };
        Ok(self.store_call(attempt.call, call)?)
    }

    pub(super) fn settle(&mut self, attempt: Attempt, evidence: Evidence) -> Result<()> {
        use CallState::{Claimed, Paused, Ready, Sent, Unknown};

        let name = attempt.call;
        let mut call = self.last_attempt(attempt)?;
        match (call.state, evidence) {
            (Paused { .. } | Ready { .. }, _)
            | (Sent { .. } | Claimed { .. }, Evidence::NotDone { .. })
            | (Unknown { .. }, Evidence::Lost) => return Err(Refusal::WrongState.into()),

            (Claimed { since, .. }, Evidence::Lost) => {
                call.state = Unknown { since };
                self.store_call(name, call)?;
            }
            (Sent { .. }, Evidence::Lost) => {
                self.pay(name, &call, call.terms.worst)?;
                let time = self.now.after(call.pause_after_loss());
                call.was_lost = true;
                self.again(name, call, time)?;
            }
            (Sent { .. }, Evidence::Failed { cost, pause }) => {
                self.pay(name, &call, cost)?;
                self.again(name, call, self.now.after(pause.max(call.pause())))?;
            }

            (Claimed { .. } | Unknown { .. }, Evidence::Failed { cost, .. })
            | (Unknown { .. }, Evidence::NotDone { cost }) => {
                self.pay(name, &call, cost)?;
                self.end_call(name, Outcome::Failed)?;
            }
            (
                Sent { .. } | Claimed { .. } | Unknown { .. },
                Evidence::Answered { answer, cost },
            ) => {
                self.pay(name, &call, cost)?;
                let fits = length(&answer) <= call.terms.room;
                let outcome = if fits {
                    Outcome::Answered(answer)
                } else {
                    Outcome::TooLarge
                };
                self.end_call(name, outcome)?;
            }
        }
        Ok(())
    }

    /// Nobody waits for the call any more. What isn't out never leaves.
    pub(super) fn abandon(&mut self, name: CallName) -> io::Result<()> {
        let mut call: Call = read_known(self, &row(name))?;
        call.wanted = false;
        match call.state {
            CallState::Paused { .. } => self.remove_call(name),
            CallState::Ready { .. } => {
                self.pay(name, &call, Money::ZERO)?;
                self.remove_call(name)
            }
            CallState::Sent { .. } | CallState::Claimed { .. } | CallState::Unknown { .. } => {
                self.store_call(name, call)
            }
        }
    }

    /// The call that `attempt` is the last attempt of.
    pub(super) fn last_attempt(&self, attempt: Attempt) -> Result<Call> {
        let call: Option<Call> = read(self, &row(attempt.call))?;
        let call = call.filter(|call| call.attempt == attempt.number);
        Ok(call.ok_or(Refusal::NoAttempt)?)
    }

    /// Settles the money of the last attempt.
    fn pay(&mut self, name: CallName, call: &Call, cost: Money) -> io::Result<()> {
        let boundary = state::agent(self, name.agent)?.boundary;
        match call.held() {
            Some(held) => self.spend(boundary, held, cost),
            None => Ok(()),
        }
    }

    /// Makes the next attempt at `time`, if someone still waits for it.
    fn again(&mut self, name: CallName, mut call: Call, time: Time) -> io::Result<()> {
        if !call.wanted {
            return self.remove_call(name);
        }
        call.state = CallState::Paused { until: time };
        self.store_call(name, call)?;
        if time <= self.now {
            self.attempt(name)?;
        }
        Ok(())
    }

    fn end_call(&mut self, name: CallName, outcome: Outcome) -> io::Result<()> {
        let call: Call = read_known(self, &row(name))?;
        self.remove_call(name)?;
        if call.wanted {
            self.resolve(name, outcome)?;
        }
        Ok(())
    }

    fn store_call(&mut self, name: CallName, call: Call) -> io::Result<()> {
        self.clear_task(name)?;
        if let Some(task) = call.task(name) {
            self.write(Key::Task(task), ())?;
        }
        self.write(row(name), call)
    }

    fn remove_call(&mut self, name: CallName) -> io::Result<()> {
        self.clear_task(name)?;
        self.delete(&row(name))?;
        self.delete(&Key::Agent(name.agent, Part::Request(name.effect)))?;
        self.update_agent(name.agent, |agent: &mut Agent| agent.calls -= 1)
    }

    fn clear_task(&mut self, name: CallName) -> io::Result<()> {
        let call: Call = read_known(self, &row(name))?;
        match call.task(name) {
            Some(task) => self.delete(&Key::Task(task)),
            None => Ok(()),
        }
    }
}

fn row(name: CallName) -> Key {
    Key::Agent(name.agent, Part::Call(name.effect))
}
