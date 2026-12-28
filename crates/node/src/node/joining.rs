//! How a machine that began with an empty directory comes to take part (see
//! [`newcomer`](crate::newcomer)).

use std::collections::BTreeMap;

use super::Node;
use crate::Result;
use crate::fitness::Fitness;
use crate::ids::NodeId;
use crate::message::Word;
use crate::newcomer::{Asks, Life, Place, Round, Stage, Standing};

impl Node {
    pub(super) fn others(&self) -> impl Iterator<Item = NodeId> + use<> {
        let own = self.id;
        self.members
            .clone()
            .into_iter()
            .filter(move |id| *id != own)
    }

    /// Entries that a leader has sent count, even if they aren't on its own disk yet. The machine that
    /// asks may have confirmed them.
    fn place(&self) -> Place {
        Place {
            stage: self.standing.stage(),
            term: self.log.replica.term(),
            last: self.log.last(),
        }
    }

    /// Asks the others how far they are, as long as that isn't known.
    pub(super) fn ask_places(&mut self) {
        if let Standing::Asking(round, _) = self.standing {
            for other in self.others() {
                self.tell(other, Word::HowFar(round));
            }
        }
    }

    /// Tells a machine that isn't whole how far this one is.
    pub(super) fn say_place(&mut self, to: NodeId, life: Life, round: Round) {
        match self.lives.ask(to, life) {
            Asks::Late => return,
            Asks::First => self.log.replica.begin_anew(to.raft()),
            Asks::Again => {}
        }
        let place = self.place();
        // At a first start there is nothing to fill it with.
        if !place.is_blank() {
            self.fitnesses.hear(to, Fitness::Filling, self.ticks);
        }
        self.tell(to, Word::Place { life, round, place });
    }

    pub(super) fn own_fitness(&self) -> Fitness {
        match self.fitnesses.own {
            Fitness::Fit if self.standing.stage() != Stage::Whole => Fitness::Filling,
            own => own,
        }
    }

    /// Follows from now on, if all others have said how far they are.
    pub(super) fn join(&mut self) {
        let others = self.members.len() - 1;
        if self.standing.is_known_to(others) {
            self.standing = Standing::Asking(Round::Second, BTreeMap::new());
            self.ask_places();
        }
        if let Some((term, through)) = self.standing.answers(others, self.place()) {
            self.log.replica.only_follow(term, through.into());
            self.standing = Standing::Filling(through);
        }
    }

    /// Takes part in everything from now on, if this machine has all that it may have promised. The
    /// replica must have nothing left to do, so that whatever it knows is among its writes.
    pub(super) fn become_whole(&mut self) -> Result<()> {
        if let Standing::Filling(through) = self.standing
            && through <= self.log.last()
        {
            self.standing = Standing::Filled(self.log.batches());
        }
        if let Standing::Filled(batches) = self.standing
            && self.log.has_durable(batches)
        {
            self.mark.remove()?;
            self.log.replica.take_part();
            self.standing = Standing::Whole;
        }
        Ok(())
    }
}
