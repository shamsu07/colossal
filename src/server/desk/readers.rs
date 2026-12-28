//! Who has the rows read next. The server's loop does the reading, between everything else, and what
//! it finds takes memory until the desk has heard it. So only a few reads are out at once. Clients take
//! turns, and so do the customers of each.

use std::collections::{HashMap, VecDeque};

use colossal_core::Rows;

use super::super::handle::Age;
use super::Found;
use super::shares::Share;

/// The reads that are out at once. An answer has a few megabytes at most.
const OUT: usize = 64;

/// It gets no rows if they have to be current, and nobody can say now whether they are.
pub(crate) type Read = (Age, Box<dyn FnOnce(Option<&dyn Rows>) -> Found + Send>);

#[derive(Default)]
pub(crate) struct Readers {
    waiting: Line,
    out: usize,
}

/// What waits for all, or for a client, or for one of its customers.
#[derive(Default)]
struct Line {
    /// The clients or customers inside for whom something waits. Strangers have no number.
    inside: HashMap<Option<u32>, Line>,
    /// The same ones, in the order of their turns.
    turns: VecDeque<Option<u32>>,
    /// A customer's, in the order in which they came.
    reads: VecDeque<Read>,
}

impl Readers {
    pub(crate) fn add(&mut self, share: Share, read: Read) {
        let client = share.map(|prefix| prefix.client);
        let customer = share.map(|prefix| prefix.customer);
        self.waiting.push(&[client, customer], read);
    }

    /// The next read that goes out, if one may. [`Self::is_back`] has to follow for each.
    pub(crate) fn next(&mut self) -> Option<Read> {
        if self.out >= OUT {
            return None;
        }
        let read = self.waiting.pop()?;
        self.out += 1;
        Some(read)
    }

    pub(crate) fn is_back(&mut self) {
        self.out -= 1;
    }

    /// Nobody wants what waits any more.
    pub(crate) fn clear(&mut self) {
        self.waiting = Line::default();
    }
}

impl Line {
    fn is_empty(&self) -> bool {
        self.turns.is_empty() && self.reads.is_empty()
    }

    fn push(&mut self, numbers: &[Option<u32>], read: Read) {
        let [first, rest @ ..] = numbers else {
            self.reads.push_back(read);
            return;
        };
        let line = self.inside.entry(*first).or_insert_with(|| {
            self.turns.push_back(*first);
            Self::default()
        });
        line.push(rest, read);
    }

    fn pop(&mut self) -> Option<Read> {
        let Some(first) = self.turns.pop_front() else {
            return self.reads.pop_front();
        };
        let mut line = self.inside.remove(&first)?;
        let read = line.pop();
        if !line.is_empty() {
            self.inside.insert(first, line);
            self.turns.push_back(first);
        }
        read
    }
}

#[cfg(test)]
mod tests {
    use colossal_core::Prefix;

    use super::super::followers::AskId;
    use super::*;

    const STRANGER: Share = None;

    fn of(client: u32, customer: u32) -> Prefix {
        Prefix { client, customer }
    }

    fn add(readers: &mut Readers, share: Share, number: u64) {
        let id = AskId { door: 1, number };
        readers.add(
            share,
            (Age::Current, Box::new(move |_| Found::Look(id, None))),
        );
    }

    fn next(readers: &mut Readers) -> Option<u64> {
        readers.next().map(|(_, read)| match read(None) {
            Found::Look(id, _) => id.number,
            Found::Reaction(..) | Found::Audience(..) => unreachable!("only looks are added"),
        })
    }

    #[test]
    fn whoever_asks_much_holds_up_only_themselves() {
        let mut readers = Readers::default();
        for number in 0..10 {
            add(&mut readers, STRANGER, number);
        }
        add(&mut readers, Some(of(1, 1)), 100);
        add(&mut readers, Some(of(1, 2)), 200);
        add(&mut readers, Some(of(1, 1)), 101);
        let order: Vec<_> = std::iter::from_fn(|| next(&mut readers)).collect();
        assert_eq!(order, [0, 100, 1, 200, 2, 101, 3, 4, 5, 6, 7, 8, 9]);
        assert!(readers.waiting.inside.is_empty());
    }

    #[test]
    fn many_customers_of_one_client_leave_another_client_its_turn() {
        let mut readers = Readers::default();
        for customer in 0..10 {
            add(&mut readers, Some(of(1, customer)), u64::from(customer));
        }
        add(&mut readers, Some(of(2, 1)), 100);
        add(&mut readers, Some(of(2, 1)), 101);
        let order: Vec<_> = std::iter::from_fn(|| next(&mut readers)).collect();
        assert_eq!(order, [0, 100, 1, 101, 2, 3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn only_a_few_reads_are_out_at_once() {
        let mut readers = Readers::default();
        for number in 0..100 {
            add(&mut readers, Some(of(1, 1)), number);
        }
        while next(&mut readers).is_some() {}
        assert_eq!(readers.out, OUT);
        readers.is_back();
        assert_eq!(next(&mut readers), u64::try_from(OUT).ok());
        assert_eq!(next(&mut readers), None);
    }
}
