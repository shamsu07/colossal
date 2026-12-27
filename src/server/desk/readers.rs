//! Who has the rows read next. The server's loop does the reading, between everything else, and what
//! it finds takes memory until the desk has heard it. So only a few reads are out at once, and every
//! key gets its turn.

use std::collections::{HashMap, VecDeque};

use colossal_core::Rows;
use colossal_door::Signature;

use super::Found;

/// The reads that are out at once. An answer has a few megabytes at most.
const OUT: usize = 64;

/// It gets no rows if nobody can say now whether they are current.
pub(crate) type Read = Box<dyn FnOnce(Option<&dyn Rows>) -> Found + Send>;

#[derive(Default)]
pub(crate) struct Readers {
    /// What waits, by the key that wants it. None is empty.
    waiting: HashMap<Signature, VecDeque<Read>>,
    /// The keys for which something waits, in the order of their turns.
    turns: VecDeque<Signature>,
    out: usize,
}

impl Readers {
    pub(crate) fn add(&mut self, signature: Signature, read: Read) {
        let own = self.waiting.entry(signature).or_default();
        if own.is_empty() {
            self.turns.push_back(signature);
        }
        own.push_back(read);
    }

    /// The next read that goes out, if one may. [`Self::is_back`] has to follow for each.
    pub(crate) fn next(&mut self) -> Option<Read> {
        if self.out >= OUT {
            return None;
        }
        let signature = self.turns.pop_front()?;
        let mut own = self.waiting.remove(&signature)?;
        let read = own.pop_front()?;
        if !own.is_empty() {
            self.waiting.insert(signature, own);
            self.turns.push_back(signature);
        }
        self.out += 1;
        Some(read)
    }

    pub(crate) fn is_back(&mut self) {
        self.out -= 1;
    }

    /// Nobody wants what waits any more.
    pub(crate) fn clear(&mut self) {
        self.waiting.clear();
        self.turns.clear();
    }
}

#[cfg(test)]
mod tests {
    use colossal_core::{Caller, Digest};

    use super::super::followers::AskId;
    use super::*;

    fn key(number: u8) -> Signature {
        Signature {
            caller: Caller::FIRST,
            hash: Digest([number; 32]),
        }
    }

    fn add(readers: &mut Readers, signature: Signature, number: u64) {
        let id = AskId { door: 1, number };
        readers.add(signature, Box::new(move |_| Found::Look(id, None)));
    }

    fn next(readers: &mut Readers) -> Option<u64> {
        readers.next().map(|read| match read(None) {
            Found::Look(id, _) => id.number,
            Found::Reaction(..) | Found::Audience(..) => unreachable!("only looks are added"),
        })
    }

    #[test]
    fn whoever_asks_much_holds_up_only_themselves() {
        let mut readers = Readers::default();
        for number in 0..10 {
            add(&mut readers, key(1), number);
        }
        add(&mut readers, key(2), 100);
        add(&mut readers, key(3), 200);
        add(&mut readers, key(2), 101);
        let order: Vec<_> = std::iter::from_fn(|| next(&mut readers)).collect();
        assert_eq!(order, [0, 100, 200, 1, 101, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert!(readers.waiting.is_empty());
    }

    #[test]
    fn only_a_few_reads_are_out_at_once() {
        let mut readers = Readers::default();
        for number in 0..100 {
            add(&mut readers, key(1), number);
        }
        while next(&mut readers).is_some() {}
        assert_eq!(readers.out, OUT);
        readers.is_back();
        assert_eq!(next(&mut readers), u64::try_from(OUT).ok());
        assert_eq!(next(&mut readers), None);
    }
}
