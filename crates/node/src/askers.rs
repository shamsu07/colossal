//! Those who asked something here that another machine has to answer.

use std::collections::BTreeMap;

use crate::ids::{Asker, NodeId};

/// Who waits for an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Who {
    Here(Asker),
    /// The other machine's asker, by the number of its question.
    There(NodeId, u64),
}

/// How many ticks a question may take that went to the leader. The leader itself gives up its lead
/// long before, if it can't reach a majority.
const PATIENCE: u64 = 50;

pub(crate) struct Askers {
    /// The number of the next question. It begins at random, so that an answer to a question from
    /// before a restart fits none.
    next: u64,
    /// The questions that the leader has, by number.
    asked: BTreeMap<u64, Asked>,
    /// Reads that may begin once the log is applied through an entry, by its index. The second
    /// number tells them apart.
    reads: BTreeMap<(u64, u64), Asker>,
}

struct Asked {
    asker: Asker,
    leader: NodeId,
    /// The tick at which it has taken too long.
    end: u64,
}

impl Askers {
    pub(crate) fn new(random: u64) -> Self {
        Self {
            // Nobody asks often enough to run out of the other half.
            next: random / 2,
            asked: BTreeMap::new(),
            reads: BTreeMap::new(),
        }
    }

    /// The number for a question that goes to the leader.
    pub(crate) fn ask(&mut self, asker: Asker, leader: NodeId, tick: u64) -> u64 {
        let number = self.number();
        let end = tick + PATIENCE;
        let asked = Asked { asker, leader, end };
        self.asked.insert(number, asked);
        number
    }

    /// Who asked this machine the question with that number, if it is still open.
    pub(crate) fn answered(&mut self, number: u64, by: NodeId) -> Option<Asker> {
        if self.asked.get(&number)?.leader != by {
            return None;
        }
        self.asked.remove(&number).map(|asked| asked.asker)
    }

    /// Those whose question took too long, or whose leader isn't `leader` any more.
    pub(crate) fn give_up(&mut self, tick: u64, leader: Option<NodeId>) -> Vec<Asker> {
        let is_over = |_: &u64, asked: &mut Asked| {
            asked.end <= tick || leader.is_some_and(|leader| leader != asked.leader)
        };
        let over = self.asked.extract_if(.., is_over);
        over.map(|(_, asked)| asked.asker).collect()
    }

    /// The asker may read once the log is applied through `index`.
    pub(crate) fn read_at(&mut self, index: u64, asker: Asker) {
        let number = self.number();
        self.reads.insert((index, number), asker);
    }

    pub(crate) fn take_readers(&mut self, applied: u64) -> impl Iterator<Item = Asker> {
        let later = self.reads.split_off(&(applied + 1, 0));
        std::mem::replace(&mut self.reads, later).into_values()
    }

    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Asker = Asker(1);
    const B: Asker = Asker(2);

    #[test]
    fn only_the_leader_that_was_asked_may_answer_and_only_once() {
        let mut askers = Askers::new(7);
        let number = askers.ask(A, NodeId(1), 0);
        assert_eq!(askers.answered(number, NodeId(2)), None);
        assert_eq!(askers.answered(number, NodeId(1)), Some(A));
        assert_eq!(askers.answered(number, NodeId(1)), None);
    }

    #[test]
    fn a_question_ends_with_the_lead_or_with_patience() {
        let mut askers = Askers::new(7);
        askers.ask(A, NodeId(1), 0);
        askers.ask(B, NodeId(2), 1);
        assert_eq!(askers.give_up(1, None), []);
        assert_eq!(askers.give_up(1, Some(NodeId(2))), [A]);
        assert_eq!(askers.give_up(PATIENCE, Some(NodeId(2))), []);
        assert_eq!(askers.give_up(1 + PATIENCE, None), [B]);
    }

    #[test]
    fn a_read_waits_until_its_entry_is_applied() {
        let mut askers = Askers::new(7);
        askers.read_at(5, A);
        askers.read_at(6, B);
        assert!(askers.take_readers(4).next().is_none());
        assert!(askers.take_readers(5).eq([A]));
        assert!(askers.take_readers(9).eq([B]));
    }
}
