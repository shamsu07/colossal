//! The course of a record: into the log, through the majority, onto the state, and from there to
//! whoever has to act on it or waits for it.

use std::mem;

use colossal_core::Refusal;

use super::{Node, REPEAT};
use crate::Result;
use crate::action::{Action, Answer};
use crate::lead::{Lead, encode};
use crate::message::Reply;
use crate::state::Applied;
use crate::work::Work;

impl Node {
    /// Goes on until there is nothing left that the machine can do without its caller.
    pub(super) fn advance(&mut self) -> Result<()> {
        self.join();
        loop {
            self.follow_lead();
            let committed = self.log.replica.advance();
            self.state.committed(committed);
            self.apply()?;
            self.tell_evidence();
            if !self.lead_on()? {
                break;
            }
        }
        self.become_whole()?;
        self.send()?;
        for asker in self.askers.take_readers(self.state.applied()) {
            self.actions.push(Action::Answer(asker, Answer::Current));
        }
        self.begin_chores()
    }

    /// Begins or ends the lead when Raft says so. All that is under way belongs to one term.
    pub(super) fn follow_lead(&mut self) {
        let replica = &self.log.replica;
        let term = replica.is_leader().then(|| replica.term());
        if self.lead.as_ref().map(|lead| lead.term) == term {
            return;
        }
        self.fitnesses.begin_lead(self.ticks + REPEAT + 1);
        if let Some(mut lead) = mem::replace(&mut self.lead, term.map(Lead::new)) {
            if let Some(work) = lead.work.take() {
                self.actions.extend(work.end());
            }
            for who in lead.into_askers() {
                self.reply(who, Reply::AskAgain);
            }
        }
    }

    fn apply(&mut self) -> Result<()> {
        while let Some(entry) = self.state.next() {
            let applied = self.state.apply(&entry)?;
            if let Some(applied) = applied {
                self.pass_on(&applied)?;
            }
            if let Some(lead) = &mut self.lead
                && lead.work.is_none()
                && lead.term == entry.term
            {
                lead.work = Some(Work::begin(lead.term, self.state.rows())?);
                self.ask_for_gateways();
                self.claimed.tell_again();
            }
        }
        Ok(())
    }

    /// Tells everyone here what came of a record.
    fn pass_on(&mut self, applied: &Applied) -> Result<()> {
        let rows = self.state.rows();
        let nothing = colossal_core::Applied::default();
        let done = applied.result.as_ref().unwrap_or(&nothing);
        let settled = done
            .settled
            .iter()
            .map(|&(caller, id)| Action::Settled(caller, id));
        self.actions.extend(settled);
        let calls = self
            .claimed
            .applied(rows, (applied.news, &done.tasks), self.now)?;
        self.actions.extend(calls);
        let Some(lead) = &mut self.lead else {
            return Ok(());
        };
        if let Some(work) = &mut lead.work {
            work.applied(rows, applied.news, done)?;
        }
        if let Some(who) = lead.applied(applied.number.0) {
            let reply = match &applied.result {
                Ok(_) => Reply::Done(applied.number),
                Err(Refusal::Repeated(number)) => Reply::Done(*number),
                Err(refusal) => Reply::Refused(*refusal),
            };
            self.reply(who, reply);
        }
        Ok(())
    }

    /// Puts into the log what a leader has to say by now. True if there was anything, so that it is
    /// sent at once.
    fn lead_on(&mut self) -> Result<bool> {
        let Some(lead) = &mut self.lead else {
            return Ok(false);
        };
        if let Some(work) = &mut lead.work {
            work.look_at_time(self.state.rows(), self.now)?;
            if mem::take(&mut self.is_new_round) {
                work.begin_round(self.state.rows())?;
            }
            self.actions.extend(work.take_actions());
            for record in work.take_records() {
                lead.propose(encode(self.state.rows(), &record, self.now)?, None);
            }
        }
        let replica = &mut self.log.replica;
        let confirmed = lead.take_confirmed(replica);
        let asks = lead.confirm_reads(replica, &mut self.reads);
        let proposes = lead.flush(replica)?;
        for who in confirmed {
            self.reply(who, Reply::ReadAt(self.log.replica.applied()));
        }
        Ok(asks || proposes)
    }
}
