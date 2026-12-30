//! Calls: one attempt after the other, each with money of its own.
//!
//! ```text
//!            +------------- Failed, or Lost with money left ------------+
//!            v                                                          |
//!   +---> Paused --repeat, keyed--> Sent -------------------------------+--> gone
//!   |        |
//!  yes       +-----once--> Ready --Claim--> Claimed --Lost--> Unknown -----> gone
//!   |        v               |
//!   +---- Asking <-----------+
//! ```
//!
//! In a state that is restored from a copy, `Ready` and `Claimed` calls are `Unknown` at once.
//!
//! A tool may want a person's yes to each request. It is looked at right before each sending, like the
//! tool itself, and a call without one, or with one that is too old, asks.
//!
//! A call goes when an attempt is answered or can't be repeated. If its wait ended first, it goes as
//! soon as nothing is out. What a lost attempt may have cost counts as spent, since nobody can tell
//! better.

use std::io;

use crate::agent::{Agent, Deed, Longest, Stage};
use crate::call::{
    Call, CallState, Decision, Evidence, Sending, Terms, ToolRequest, Verdict, WaitOn,
};
use crate::changes::Changes;
use crate::error::{Breach, Refusal, Result};
use crate::event::{Outcome, length};
use crate::ids::{AgentRef, Attempt, CallName, EffectId, GatewayId, Money, Time};
use crate::key::{Key, Part};
use crate::limits;
use crate::record::NewCall;
use crate::rows::{Rows, read, read_known, walk_agent};
use crate::state;
use crate::tool::{NoCall, Tool};
use crate::toolbox::{Found, find_tool};
use crate::tree;

use super::step::Halt;

impl Changes<'_> {
    /// Makes a call and its first attempt. One that may not go out ends at once, and the code learns of
    /// it as of any other end, so that its turn runs again the same way.
    pub(super) fn make_call(&mut self, name: CallName, new: NewCall) -> Result<Deed, Halt> {
        let found = match &new.tool {
            Some(_) => find_tool(self, name.agent, &new.address, new.tool.as_ref())?,
            None => self.only_tool(name.agent, &new.address)?,
        };
        let terms = found.and_then(|found| {
            let (terms, deadline) = found.tool.terms(&new.less, self.now)?;
            Ok((found, terms, deadline))
        });
        match terms {
            Ok((
                Found {
                    name: tool_name,
                    tool,
                    ..
                },
                terms,
                deadline,
            )) => {
                let deed = self.wait_for(name, new.tag, deadline, (WaitOn::Call, 0))?;
                let request = ToolRequest {
                    tool: tool_name,
                    address: new.address,
                    content: new.content,
                };
                self.store_new(name, request, terms)?;
                self.attempt(name, &tool)?;
                Ok(deed)
            }
            Err(reason) => {
                let deed = self.wait_for(name, new.tag, self.now, (WaitOn::Call, 0))?;
                self.resolve(name, Outcome::Refused(reason))?;
                Ok(deed)
            }
        }
    }

    fn store_new(
        &mut self,
        name: CallName,
        request: ToolRequest,
        terms: Terms,
    ) -> Result<(), Halt> {
        if state::agent(self, name.agent)?.calls >= limits::WAITS {
            return Err(Breach::TooManyWaits.into());
        }
        self.update_agent(name.agent, |agent| agent.calls += 1)?;
        let bytes = length(&request.content);
        self.write(request_row(name), request)?;
        let call = Call {
            terms,
            attempt: 0,
            wanted: true,
            was_lost: false,
            agreed: None,
            state: CallState::Paused {
                since: self.now,
                until: self.now,
            },
        };
        self.write(row(name), call)?;
        Ok(self.note_longest(name, bytes)?)
    }

    /// Keeps this new request in the place of the turn's longest, unless that is longer.
    fn note_longest(&mut self, name: CallName, bytes: u64) -> io::Result<()> {
        if self
            .longest(name.agent)?
            .is_some_and(|longest| longest.bytes > bytes)
        {
            return Ok(());
        }
        self.forget_longest(name.agent)?;
        let call = name.effect;
        self.update_turn(name.agent, |turn| {
            turn.longest = Some(Longest { call, bytes });
        })
    }

    /// Lets go of the open turn's longest request. Its row stays for as long as its call.
    pub(super) fn forget_longest(&mut self, agent: AgentRef) -> io::Result<()> {
        let Some(Longest { call: effect, .. }) = self.longest(agent)? else {
            return Ok(());
        };
        self.update_turn(agent, |turn| turn.longest = None)?;
        let name = CallName { agent, effect };
        match read::<Call>(self, &row(name))? {
            Some(_) => Ok(()),
            None => self.delete(&request_row(name)),
        }
    }

    fn longest(&self, agent: AgentRef) -> io::Result<Option<Longest>> {
        Ok(match state::agent(self, agent)?.stage {
            Stage::Open(turn) => turn.longest,
            Stage::Idle | Stage::Ended => None,
        })
    }

    /// Makes the next attempt, if the agent still has the tool.
    pub(super) fn retry(&mut self, name: CallName) -> io::Result<()> {
        match self.check_tool(name)? {
            Ok(tool) => self.attempt(name, &tool),
            Err(reason) => self.end_call(name, Outcome::Refused(reason)),
        }
    }

    /// The tool of the call as it is now, if the call may still go out through it.
    fn check_tool(&self, name: CallName) -> io::Result<Result<Tool, NoCall>> {
        let call: Call = read_known(self, &row(name))?;
        let request: ToolRequest = read_known(self, &request_row(name))?;
        let found = find_tool(self, name.agent, &request.address, Some(&request.tool))?;
        Ok(found.and_then(|found| found.tool.check(call.terms).map(|()| found.tool)))
    }

    /// Sets room and money aside for the next attempt. Without room, without a person's yes or in a
    /// boundary that is stopped the call waits, without money it ends.
    fn attempt(&mut self, name: CallName, tool: &Tool) -> io::Result<()> {
        let mut call: Call = read_known(self, &row(name))?;
        if call.must_ask(tool, self.now) {
            call.state = CallState::Asking;
            return self.store_call(name, call);
        }
        let since = match call.state {
            CallState::Paused { since, .. } => since,
            CallState::Asking
            | CallState::Ready { .. }
            | CallState::Sent { .. }
            | CallState::Claimed { .. }
            | CallState::Unknown { .. } => self.now,
        };
        let boundary = state::agent(self, name.agent)?.boundary;
        if !tree::is_running(self, boundary)? {
            let until = self.now.after(limits::PAUSED);
            call.state = CallState::Paused { since, until };
            return self.store_call(name, call);
        }
        if !self.set_room_aside(name, call.terms.room)? {
            let until = self.next_try(since);
            call.state = CallState::Paused { since, until };
            return self.store_call(name, call);
        }
        if let Some(short) = self.shortage(name.agent, call.terms.worst)? {
            return self.end_call(name, Outcome::NoMoney(short));
        }
        self.set_money_aside(name.agent, call.terms.worst)?;
        call.attempt += 1;
        call.state = match call.terms.sending {
            Sending::Once => CallState::Ready { since: self.now },
            Sending::Repeat | Sending::Keyed => CallState::Sent { since: self.now },
        };
        self.store_call(name, call)
    }

    /// Lets one gateway send a `once` call, unless the agent has lost the tool.
    pub(super) fn claim(&mut self, attempt: Attempt, gateway: GatewayId) -> Result<()> {
        let mut call = self.last_attempt(attempt)?;
        let CallState::Ready { since } = call.state else {
            return Err(Refusal::WrongState.into());
        };
        let boundary = state::agent(self, attempt.call.agent)?.boundary;
        if !tree::is_running(self, boundary)? {
            return Err(Refusal::Stopped.into());
        }
        match self.check_tool(attempt.call)? {
            Err(reason) => {
                self.pay(attempt.call, &call, Money::ZERO)?;
                return Ok(self.end_call(attempt.call, Outcome::Refused(reason))?);
            }
            Ok(tool) if call.must_ask(&tool, self.now) => {
                self.pay(attempt.call, &call, Money::ZERO)?;
                // No gateway had it, so there was no attempt.
                call.attempt -= 1;
                call.state = CallState::Asking;
            }
            Ok(_) => call.state = CallState::Claimed { since, gateway },
        }
        Ok(self.store_call(attempt.call, call)?)
    }

    /// A person says whether a call may go out.
    pub(super) fn decide(&mut self, decision: Decision) -> Result<()> {
        let name = decision.call;
        let call: Option<Call> = read(self, &row(name))?;
        let mut call = call.ok_or(Refusal::NoWait)?;
        if call.state != CallState::Asking {
            return Err(Refusal::WrongState.into());
        }
        let request: ToolRequest = read_known(self, &request_row(name))?;
        if request.digest(call.terms.worst) != decision.digest {
            return Err(Refusal::OtherRequest.into());
        }
        match decision.verdict {
            Verdict::Yes { lasts } => {
                call.agreed = Some(self.now.after(lasts));
                self.store_call(name, call)?;
                Ok(self.retry(name)?)
            }
            Verdict::No => Ok(self.end_call(name, Outcome::Refused(NoCall::SaidNo))?),
        }
    }

    pub(super) fn settle(&mut self, attempt: Attempt, evidence: Evidence) -> Result<()> {
        use CallState::{Asking, Claimed, Paused, Ready, Sent, Unknown};

        let name = attempt.call;
        let mut call = self.last_attempt(attempt)?;
        match (call.state, evidence) {
            (Paused { .. } | Asking | Ready { .. }, _)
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

    /// Whether a `once` call has happened can't be known any more, not even of one that no gateway had
    /// here. One that may repeat goes on as if its gateway were gone.
    pub(super) fn doubt(&mut self, name: CallName) -> io::Result<()> {
        let mut call: Call = read_known(self, &row(name))?;
        match call.state {
            CallState::Ready { since } | CallState::Claimed { since, .. } => {
                call.state = CallState::Unknown { since };
                self.store_call(name, call)
            }
            CallState::Paused { .. }
            | CallState::Asking
            | CallState::Sent { .. }
            | CallState::Unknown { .. } => Ok(()),
        }
    }

    /// Nobody waits for the call any more. What isn't out never leaves.
    pub(super) fn abandon(&mut self, name: CallName) -> io::Result<()> {
        let mut call: Call = read_known(self, &row(name))?;
        call.wanted = false;
        match call.state {
            CallState::Paused { .. } | CallState::Asking => self.remove_call(name),
            CallState::Ready { .. } => {
                self.pay(name, &call, Money::ZERO)?;
                self.remove_call(name)
            }
            CallState::Sent { .. } | CallState::Claimed { .. } | CallState::Unknown { .. } => {
                self.store_call(name, call)
            }
        }
    }

    /// Forgets the calls of an agent that is being deleted of which nobody can tell whether they
    /// happened. They count as paid, like any attempt that is lost.
    pub(super) fn give_up_unknown(&mut self, agent: AgentRef) -> io::Result<()> {
        let parts = Part::Call(EffectId::FIRST)..Part::Request(EffectId::FIRST);
        let calls = walk_agent(self, agent.rows(parts), |part| {
            if let Part::Call(effect) = part {
                Some(effect)
            } else {
                None
            }
        });
        let calls: Vec<(EffectId, Call)> = calls.collect::<io::Result<_>>()?;
        for (effect, call) in calls {
            if let CallState::Unknown { .. } = call.state {
                let name = CallName { agent, effect };
                self.pay(name, &call, call.terms.worst)?;
                self.remove_call(name)?;
            }
        }
        Ok(())
    }

    /// The call that `attempt` is the last attempt of.
    pub(super) fn last_attempt(&self, attempt: Attempt) -> Result<Call> {
        let call: Option<Call> = read(self, &row(attempt.call))?;
        let call = call.filter(|call| call.attempt == attempt.number);
        Ok(call.ok_or(Refusal::NoAttempt)?)
    }

    /// Settles the money of the last attempt.
    fn pay(&mut self, name: CallName, call: &Call, cost: Money) -> io::Result<()> {
        match call.held() {
            Some(held) => self.spend(name.agent, held, cost),
            None => Ok(()),
        }
    }

    /// Makes the next attempt at `time`, if someone still waits for it.
    fn again(&mut self, name: CallName, mut call: Call, time: Time) -> io::Result<()> {
        if !call.wanted {
            return self.remove_call(name);
        }
        call.state = CallState::Paused {
            since: self.now,
            until: time,
        };
        self.store_call(name, call)?;
        if time <= self.now {
            self.retry(name)?;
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
        let longest = self.longest(name.agent)?;
        if longest.is_none_or(|longest| longest.call != name.effect) {
            self.delete(&request_row(name))?;
        }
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

fn request_row(name: CallName) -> Key {
    Key::Agent(name.agent, Part::Request(name.effect))
}
