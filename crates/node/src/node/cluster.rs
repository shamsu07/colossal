//! What the machines say to each other, and what each does as time passes. No machine is believed
//! what it can't know.

use colossal_core::{Attempt, Evidence, GatewayId};
use colossal_store::decode_record;
use raft::eraftpb::{self, MessageType};

use super::{Node, REPEAT};
use crate::Result;
use crate::action::Answer;
use crate::askers::Who;
use crate::copies::{Next, Sending};
use crate::ids::NodeId;
use crate::message::{Message, Reply, Word};
use crate::rows;
use crate::work::Work;

impl Node {
    /// Takes a message from another machine, which has to have proved that it is `from`.
    pub fn receive(&mut self, from: NodeId, message: Message) {
        self.run(|node| {
            if from == node.id || !node.members.contains(&from) {
                return Ok(());
            }
            node.hear(from, message.0)
        });
    }

    fn hear(&mut self, from: NodeId, word: Word) -> Result<()> {
        match word {
            Word::Raft(message) => return self.hear_raft(from, *message),
            Word::Submit { number, submission } => {
                self.take_submission(Who::There(from, number), *submission);
            }
            Word::Read { number } => {
                let who = Who::There(from, number);
                match &mut self.lead {
                    Some(lead) => lead.read(who),
                    None => self.reply(who, Reply::AskAgain),
                }
            }
            Word::Reply { number, reply } => {
                if let Some(asker) = self.askers.answered(number, from) {
                    self.reply(Who::Here(asker), reply);
                }
            }
            Word::IsGone(gateway) => {
                if self.claimed.is_gone(gateway) {
                    self.tell(from, Word::Gone(gateway));
                }
            }
            Word::Gone(gateway) => {
                if NodeId::of(gateway) == from
                    && let Some(work) = self.work()
                {
                    work.gone(gateway);
                }
            }
            Word::Evidence { attempt, evidence } => {
                return self.hear_evidence(from, attempt, evidence);
            }
            Word::Piece {
                record,
                place,
                bytes,
            } => return self.take_piece(from, (record, place), bytes),
            Word::Has { record, pieces } => {
                let ticks = self.ticks;
                if let Some(sending) = self.sending()
                    && (sending.to, sending.record) == (from, record)
                {
                    let next = sending.has(pieces, ticks);
                    self.go_on_sending(next);
                }
            }
        }
        Ok(())
    }

    fn hear_raft(&mut self, from: NodeId, message: eraftpb::Message) -> Result<()> {
        let is_whole = |index| self.coming.is_whole(index);
        let is_snapshot = message.msg_type() == MessageType::MsgSnapshot;
        let has_state = !is_snapshot || is_whole(message.get_snapshot().get_metadata().index);
        // What isn't a record here would stop every machine that applies it.
        let is_record = |entry: &eraftpb::Entry| {
            let mut bytes = entry.data.as_slice();
            bytes.is_empty() || decode_record(&mut bytes).is_ok() && bytes.is_empty()
        };
        let bytes = message.entries.iter().map(|entry| entry.data.len()).sum();
        if message.from == from.raft()
            && has_state
            && message.entries.iter().all(is_record)
            && self.log.make_room(bytes)
        {
            self.log.replica.receive(message)?;
            if is_snapshot {
                // Now the log knows that it starts there, so no piece takes the copy's place.
                self.advance()?;
            }
        }
        Ok(())
    }

    /// Only the machine of the gateway that has the call can know what became of it.
    fn hear_evidence(&mut self, from: NodeId, attempt: Attempt, evidence: Evidence) -> Result<()> {
        let gateway = rows::claimed_by(self.state.rows(), attempt)?;
        if gateway.map(NodeId::of) == Some(from)
            && let Some(work) = self.work()
        {
            work.settle(attempt, evidence);
        }
        Ok(())
    }

    /// Call this every 100 ms. Leaders are elected after 10 to 20 ticks without one.
    pub fn tick(&mut self) {
        self.run(|node| {
            node.ticks += 1;
            if node.lead.is_some() || !node.log.is_behind() {
                node.log.replica.tick();
            }
            let ticks = node.ticks;
            if let Some(work) = node.work() {
                work.tick(ticks);
            }
            for asker in node.askers.give_up(ticks, node.leader()) {
                node.answer(asker, Answer::AskAgain);
            }
            node.tick_sending();
            if ticks.is_multiple_of(REPEAT) {
                node.ask_for_gateways();
                // What a leader has told itself is in its log, or goes with the lead.
                if node.lead.is_none() {
                    node.tell_all_evidence();
                }
            }
            Ok(())
        });
    }

    fn work(&mut self) -> Option<&mut Work> {
        self.lead.as_mut()?.work.as_mut()
    }

    /// Asks which of the gateways that may have sent a `once` call are gone.
    pub(super) fn ask_for_gateways(&mut self) {
        let Some(work) = self.work() else {
            return;
        };
        let gateways: Vec<GatewayId> = work.gateways().collect();
        for gateway in gateways {
            let machine = NodeId::of(gateway);
            if machine != self.id {
                self.tell(machine, Word::IsGone(gateway));
            } else if self.claimed.is_gone(gateway)
                && let Some(work) = self.work()
            {
                work.gone(gateway);
            }
        }
    }

    /// Tells the leader what became of this machine's `once` calls, as far as the log lacks it.
    pub(super) fn tell_all_evidence(&mut self) {
        let evidence: Vec<_> = self.claimed.evidence().collect();
        for (attempt, evidence) in evidence {
            self.tell_evidence(attempt, evidence);
        }
    }

    pub(super) fn tell_evidence(&mut self, attempt: Attempt, evidence: Evidence) {
        match self.leader() {
            Some(leader) if leader != self.id => {
                self.tell(leader, Word::Evidence { attempt, evidence });
            }
            Some(_) => {
                if let Some(work) = self.work() {
                    work.settle(attempt, evidence);
                }
            }
            None => {}
        }
    }

    pub(super) fn sending(&mut self) -> Option<&mut Sending> {
        self.lead.as_mut()?.sending.as_mut()
    }

    fn tick_sending(&mut self) {
        let Some(sending) = self.lead.as_ref().and_then(|lead| lead.sending.as_ref()) else {
            return;
        };
        let matched = self.log.replica.matched(sending.to.raft());
        let next = sending.tick(self.ticks, matched);
        self.go_on_sending(next);
    }

    pub(super) fn go_on_sending(&mut self, next: Next) {
        let Some(lead) = &mut self.lead else {
            return;
        };
        let Some(sending) = &lead.sending else {
            return;
        };
        let (number, to) = (sending.number, sending.to);
        match next {
            Next::Nothing => {}
            Next::Read(rest) => self.act(crate::chore::Kind::Read(number, rest)),
            Next::Tell(message) => self.tell(to, message.0),
            // Raft sends nothing else to the machine until it hears how it went.
            Next::Arrived | Next::GiveUp => {
                lead.sending = None;
                let (term, has_arrived) = (lead.term, matches!(next, Next::Arrived));
                let replica = &mut self.log.replica;
                replica.snapshot_sent(to.raft(), term, has_arrived);
            }
        }
    }
}
