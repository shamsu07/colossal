//! What the disk has to do, and what follows once it has.

use colossal_core::RecordNumber;
use raft::eraftpb;

use super::Node;
use crate::Result;
use crate::action::Action;
use crate::chore::{Kind, Outcome};
use crate::copies::{Piece, Sending};
use crate::fitness::Fitness;
use crate::ids::NodeId;
use crate::log::Durable;
use crate::message::{Message, Word};
use crate::state::{CHECKPOINT, CHECKPOINT_IF_FULL};

impl Node {
    pub(super) fn take_outcome(&mut self, outcome: Outcome) -> Result<()> {
        match outcome {
            Outcome::Appended(number, append) => {
                self.log.appended(number, append);
                self.count_batches()?;
            }
            Outcome::Rewritten(number, journal) => {
                self.log.rewritten(number, journal);
                self.count_batches()?;
            }
            Outcome::Extended(next) => {
                if let Some(next) = self.log.extended(next) {
                    self.act(Kind::Extend(next));
                }
            }
            Outcome::Checkpointed(written, archive, covered) => {
                let checkpoint = (written, archive, covered);
                let free = self.state.checkpointed(&mut self.log.replica, checkpoint)?;
                self.act(free);
            }
            Outcome::Shrunk(archive) => self.state.shrunk(archive),
            Outcome::Freed => {}
            Outcome::Read(number, piece) => {
                let ticks = self.ticks;
                if let Some(sending) = self.sending()
                    && sending.number == number
                {
                    let next = sending.read(piece, ticks);
                    self.go_on_sending(next);
                }
            }
            Outcome::Took(received) => {
                let from = self.leader();
                match received {
                    Ok(received) => {
                        if let Some((record, pieces)) = self.coming.written(received)
                            && let Some(leader) = from
                        {
                            self.tell(leader, Word::Has { record, pieces });
                        }
                    }
                    Err(colossal_store::Error::Damaged(_)) => self.coming.spoiled(),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }

    /// Lets go what waited for the batches that are durable by now.
    fn count_batches(&mut self) -> Result<()> {
        while let Some(durable) = self.log.next_durable() {
            if durable == Durable::Start {
                let copy = self.coming.take_whole();
                self.state
                    .install(copy.expect("only a snapshot whose copy is whole is let in"))?;
                let calls = self.claimed.skipped(self.state.rows(), self.now)?;
                self.actions.extend(calls);
            }
            self.log.replica.persisted();
        }
        Ok(())
    }

    /// Begins what the disk can do in the background.
    pub(super) fn begin_chores(&mut self) -> Result<()> {
        if let Some(next) = self.log.start_next() {
            self.act(Kind::Extend(next));
        }
        if let Some(shrink) = self.state.begin_shrinking() {
            self.act(shrink);
        }
        let pause = match self.fitnesses.own {
            Fitness::Fit | Fitness::Sick | Fitness::Leaving => CHECKPOINT,
            Fitness::Full => CHECKPOINT_IF_FULL,
        };
        let times = (self.ticks, pause);
        let checkpoint = self.state.begin_checkpoint(&mut self.log.replica, times)?;
        if let Some(checkpoint) = checkpoint {
            self.act(checkpoint);
        }
        Ok(())
    }

    /// Hands out Raft's messages. Its snapshots wait here until the state is with the machine.
    pub(super) fn send(&mut self) -> Result<()> {
        for message in self.log.replica.take_messages(true) {
            if let Some(to) = NodeId::from_raft(message.to) {
                let message = Message(Word::Raft(Box::new(message)));
                self.actions.push(Action::Tell(to, message));
            }
        }
        for snapshot in self.log.replica.take_snapshots() {
            self.begin_sending(snapshot)?;
        }
        Ok(())
    }

    /// Begins to send a copy. There is one at a time, and Raft asks again for the others.
    fn begin_sending(&mut self, snapshot: eraftpb::Message) -> Result<()> {
        let Some(lead) = &mut self.lead else {
            return Ok(());
        };
        let record = self.state.store.saved();
        let is_same = snapshot.get_snapshot().get_metadata().index == record.0;
        match NodeId::from_raft(snapshot.to) {
            Some(to) if is_same && lead.sending.is_none() => {
                self.copies += 1;
                let number = self.copies;
                let copy = Box::new(self.state.store.copy()?);
                lead.sending = Some(Sending::new(number, to, snapshot, self.ticks));
                self.act(Kind::Read(number, copy));
            }
            _ => {
                let replica = &mut self.log.replica;
                replica.snapshot_sent(snapshot.to, lead.term, false);
            }
        }
        Ok(())
    }

    /// A piece of a copy, which only the leader sends.
    pub(super) fn take_piece(
        &mut self,
        from: NodeId,
        (record, place): (RecordNumber, u64),
        bytes: Vec<u8>,
    ) -> Result<()> {
        if self.leader() != Some(from) || record.0 <= self.log.replica.applied() {
            return Ok(());
        }
        // The log on disk is about to start after the copy that is here.
        if self.log.replica.restoring() {
            return Ok(());
        }
        let incoming = match self.coming.take(record, place) {
            Piece::First => Box::new(self.state.store.receive()?),
            Piece::Next(incoming) => incoming,
            Piece::Has(pieces) => {
                self.tell(from, Word::Has { record, pieces });
                return Ok(());
            }
            Piece::Ignore => return Ok(()),
        };
        self.act(Kind::Take(incoming, bytes));
        Ok(())
    }
}
