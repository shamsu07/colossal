//! Whose the asks under way are. Each client has one share of them, and in it each of its customers,
//! however many keys they have. All whose key nobody has looked up yet are one client together, since
//! anyone can make up keys.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::Hash;

use colossal_core::Prefix;
use colossal_door::{Process, Signature};

/// No customer gets more than half, so the client's others find room.
const MOST: usize = Process::ASKS / 2;
/// And no client more than this, since it makes as many customers as it likes.
const MOST_OF_CLIENT: usize = Process::ASKS / 4 * 3;
/// The keys that are remembered. For one more, all are looked up again.
const KNOWN: usize = 100_000;

/// None for those whose key nobody knows.
pub(crate) type Share = Option<Prefix>;

#[derive(Default)]
pub(crate) struct Shares {
    known: HashMap<Signature, Prefix>,
    /// By the numbers of the asks.
    open: HashMap<u64, Share>,
    /// How many each customer has, and each client. None is 0.
    counts: HashMap<Share, usize>,
    clients: HashMap<Option<u32>, usize>,
}

impl Shares {
    pub(crate) fn of(&self, signature: Signature) -> Share {
        self.known.get(&signature).copied()
    }

    /// An ask has come. False if there are too many like it, and then it is to be answered at once.
    pub(crate) fn begin(&mut self, number: u64, signature: Signature) -> bool {
        self.put(number, self.of(signature))
    }

    /// Someone has looked up whose key it is. False if those have too many.
    pub(crate) fn met(&mut self, number: u64, signature: Signature, share: Share) -> bool {
        match share {
            Some(_) if self.known.len() >= KNOWN => self.known.clear(),
            Some(_) => {}
            None => {
                self.known.remove(&signature);
            }
        }
        self.known.extend(share.map(|prefix| (signature, prefix)));
        // It has ended if the door did.
        match self.open.get(&number) {
            Some(before) if *before != share => {
                self.end(number);
                self.put(number, share)
            }
            Some(_) | None => true,
        }
    }

    fn put(&mut self, number: u64, share: Share) -> bool {
        self.open.insert(number, share);
        let of_customer = add(&mut self.counts, share);
        let of_client = add(&mut self.clients, client(share));
        of_customer <= MOST && of_client <= MOST_OF_CLIENT
    }

    pub(crate) fn end(&mut self, number: u64) {
        let Some(share) = self.open.remove(&number) else {
            return;
        };
        remove(&mut self.counts, share);
        remove(&mut self.clients, client(share));
    }

    #[cfg(test)]
    pub(crate) fn under_way(&self) -> usize {
        assert_eq!(self.counts.values().sum::<usize>(), self.open.len());
        assert_eq!(self.clients.values().sum::<usize>(), self.open.len());
        self.open.len()
    }

    /// All asks went with their door.
    pub(crate) fn clear(&mut self) {
        self.open.clear();
        self.counts.clear();
        self.clients.clear();
    }
}

fn client(share: Share) -> Option<u32> {
    share.map(|prefix| prefix.client)
}

/// Counts one more, and tells how many there are now.
fn add<K: Hash + Eq>(counts: &mut HashMap<K, usize>, key: K) -> usize {
    let count = counts.entry(key).or_default();
    *count += 1;
    *count
}

fn remove<K: Hash + Eq>(counts: &mut HashMap<K, usize>, key: K) {
    if let Entry::Occupied(mut count) = counts.entry(key) {
        *count.get_mut() -= 1;
        if *count.get() == 0 {
            count.remove();
        }
    }
}

#[cfg(test)]
mod tests {
    use colossal_core::{Caller, Digest};

    use super::*;

    const ONE: Share = Some(of(1, 1));
    const TWO: Share = Some(of(1, 2));

    const fn of(client: u32, customer: u32) -> Prefix {
        Prefix { client, customer }
    }

    fn key(number: u8) -> Signature {
        Signature {
            caller: Caller::FIRST,
            hash: Digest([number; 32]),
        }
    }

    /// Asks from this key, each looked up at once.
    fn ask(shares: &mut Shares, numbers: std::ops::Range<usize>, of: (u8, Share)) -> usize {
        let ask = |number: &usize| {
            let number = *number as u64;
            shares.begin(number, key(of.0)) && shares.met(number, key(of.0), of.1)
        };
        numbers.filter(ask).count()
    }

    #[test]
    fn a_customer_gets_half_however_many_keys_it_has() {
        let mut shares = Shares::default();
        assert_eq!(ask(&mut shares, 0..MOST - 1, (1, ONE)), MOST - 1);
        assert_eq!(ask(&mut shares, MOST..MOST + 2, (2, ONE)), 1);
        assert_eq!(ask(&mut shares, MOST + 2..MOST + 12, (3, TWO)), 10);
        for number in 0..3 {
            shares.end(number);
        }
        assert_eq!(ask(&mut shares, 0..3, (4, ONE)), 2);
        shares.clear();
        assert_eq!(shares.under_way(), 0);
    }

    #[test]
    fn many_customers_of_one_client_leave_room_for_another_client() {
        let mut shares = Shares::default();
        let mut customers = 0;
        let many = |number: &usize| {
            customers += 1;
            ask(
                &mut shares,
                *number..number + 1,
                (1, Some(of(1, customers))),
            ) == 1
        };
        assert_eq!((0..Process::ASKS).filter(many).count(), MOST_OF_CLIENT);
        for number in MOST_OF_CLIENT..Process::ASKS {
            shares.end(number as u64);
        }
        let rest = MOST_OF_CLIENT..Process::ASKS;
        assert_eq!(ask(&mut shares, rest, (2, Some(of(2, 1)))), MOST / 2);
        shares.end(0);
        assert_eq!(ask(&mut shares, 0..1, (3, ONE)), 1);
        assert_eq!(shares.under_way(), Process::ASKS);
    }

    #[test]
    fn strangers_have_one_share_together_and_take_nothing_of_a_customers() {
        let mut shares = Shares::default();
        assert_eq!(ask(&mut shares, 0..1, (1, ONE)), 1);
        let others = |number: &usize| {
            let key = key(2 + u8::try_from(number % 200).unwrap());
            shares.begin(*number as u64, key)
        };
        assert_eq!((1..MOST + 10).filter(others).count(), MOST);
        assert_eq!(ask(&mut shares, MOST + 10..MOST + 11, (1, ONE)), 1);
        // A key that is taken back is a stranger's.
        assert!(!shares.met(0, key(1), None));
        assert_eq!(shares.of(key(1)), None);
    }
}
