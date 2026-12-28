//! Who has a gateway's process on this machine, and who waits for one.
//!
//! Each owner of keys needs a process of its own, and a client makes owners at will. So there is a
//! most for the machine and for each client and customer, and those who wait take turns by client
//! and then by customer. A process has its place until the system has cleaned it up.

use std::collections::{BTreeMap, VecDeque};
use std::ops::Bound::{Excluded, Unbounded};

use colossal_core::{BoundaryId, GatewayId, Prefix};

/// Each takes 2 MB and more, so all of them take about 1 GB.
const MOST: usize = 500;
const MOST_OF_CLIENT: usize = MOST / 2;
const MOST_OF_CUSTOMER: usize = MOST / 4;

#[derive(Debug, Default)]
pub(super) struct Places {
    taken: BTreeMap<GatewayId, Taken>,
    /// Each owner that waits, in its customer's line or as an heir.
    waiting: BTreeMap<BoundaryId, Prefix>,
    clients: Turns<Turns<VecDeque<BoundaryId>>>,
}

#[derive(Debug)]
struct Taken {
    whose: Prefix,
    /// The process was ended for this owner, who may not have another one ended meanwhile.
    heir: Option<BoundaryId>,
}

/// Lines that take turns.
#[derive(Debug, Default)]
struct Turns<T> {
    lines: BTreeMap<u32, T>,
    last: u32,
}

/// Those who have as much together as they may.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Full {
    Customer(Prefix),
    Client(u32),
    Machine,
}

impl Full {
    fn has(self, whose: Prefix) -> bool {
        match self {
            Self::Customer(customer) => whose == customer,
            Self::Client(client) => whose.client == client,
            Self::Machine => true,
        }
    }
}

impl<T> Turns<T> {
    fn next(&self) -> Option<u32> {
        let later = self.lines.range((Excluded(self.last), Unbounded));
        let next = later.chain(&self.lines).next();
        next.map(|(number, _)| *number)
    }
}

impl Places {
    pub(super) fn is_waiting(&self, owner: BoundaryId) -> bool {
        self.waiting.contains_key(&owner)
    }

    /// Has an owner wait that doesn't yet.
    pub(super) fn wait(&mut self, owner: BoundaryId, whose: Prefix) {
        self.waiting.insert(owner, whose);
        self.line(whose).push_back(owner);
    }

    fn line(&mut self, whose: Prefix) -> &mut VecDeque<BoundaryId> {
        let client = self.clients.lines.entry(whose.client).or_default();
        client.lines.entry(whose.customer).or_default()
    }

    /// Takes the owner whose turn it is out of its line. It gets a [place](Self::take), or
    /// [stays](Self::stay), or [inherits](Self::inherit), or waits [no more](Self::forget).
    pub(super) fn next(&mut self) -> Option<BoundaryId> {
        let client = self.clients.next()?;
        self.clients.last = client;
        let customers = self.clients.lines.get_mut(&client)?;
        let customer = customers.next()?;
        customers.last = customer;
        let line = customers.lines.get_mut(&customer)?;
        let owner = line.pop_front();
        if line.is_empty() {
            customers.lines.remove(&customer);
        }
        if customers.lines.is_empty() {
            self.clients.lines.remove(&client);
        }
        owner
    }

    /// Puts an owner back that can't have a place yet. Whoever is behind it in its line can't either.
    pub(super) fn stay(&mut self, owner: BoundaryId) {
        if let Some(&whose) = self.waiting.get(&owner) {
            self.line(whose).push_front(owner);
        }
    }

    /// Puts an owner back that has no use for a place yet, behind those who may have.
    pub(super) fn pass(&mut self, owner: BoundaryId) {
        if let Some(&whose) = self.waiting.get(&owner) {
            self.line(whose).push_back(owner);
        }
    }

    pub(super) fn forget(&mut self, owner: BoundaryId) {
        self.waiting.remove(&owner);
    }

    /// Who has to give something up before this owner can have a place, if anyone.
    pub(super) fn full(&self, owner: BoundaryId) -> Option<Full> {
        let own = *self.waiting.get(&owner)?;
        let count = |full: Full| {
            let taken = self.taken.values();
            taken.filter(|taken| full.has(taken.whose)).count()
        };
        let shares = [
            (Full::Customer(own), MOST_OF_CUSTOMER),
            (Full::Client(own.client), MOST_OF_CLIENT),
            (Full::Machine, MOST),
        ];
        let mut full = shares
            .into_iter()
            .filter(|(who, most)| count(*who) >= *most);
        full.next().map(|(who, _)| who)
    }

    pub(super) fn is_of(&self, gateway: GatewayId, full: Full) -> bool {
        let taken = self.taken.get(&gateway);
        taken.is_some_and(|taken| full.has(taken.whose))
    }

    /// The owner has this gateway now.
    pub(super) fn take(&mut self, owner: BoundaryId, gateway: GatewayId) {
        if let Some(whose) = self.waiting.remove(&owner) {
            self.taken.insert(gateway, Taken { whose, heir: None });
        }
    }

    /// The owner is first in its line again once this gateway, which was ended for it, is gone.
    pub(super) fn inherit(&mut self, owner: BoundaryId, gateway: GatewayId) {
        if let Some(taken) = self.taken.get_mut(&gateway) {
            taken.heir = Some(owner);
        }
    }

    /// The system has cleaned a gateway up.
    pub(super) fn ended(&mut self, gateway: GatewayId) {
        if let Some(Taken {
            heir: Some(heir), ..
        }) = self.taken.remove(&gateway)
        {
            self.stay(heir);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    impl Places {
        /// Has clients that aren't in the log take all places but so many.
        pub(in crate::server::calls) fn fill(&mut self, left: usize) {
            for client in 1_000..1_004 {
                self.fill_customer(whose(client, 0));
            }
            for gateway in 0..left {
                self.ended(GatewayId(u64::try_from(gateway).unwrap()));
            }
        }

        /// Takes all places that this customer may have.
        pub(in crate::server::calls) fn fill_customer(&mut self, whose: Prefix) {
            for _ in 0..MOST_OF_CUSTOMER {
                let gateway = GatewayId(u64::try_from(self.taken.len()).unwrap());
                self.taken.insert(gateway, Taken { whose, heir: None });
            }
        }
    }

    fn whose(client: u32, customer: u32) -> Prefix {
        Prefix { client, customer }
    }

    /// Has so many owners of a customer wait.
    fn crowd(places: &mut Places, whose: Prefix, owners: u64) {
        for number in 0..owners {
            let numbers = u64::from(whose.client) << 48 | u64::from(whose.customer) << 32;
            places.wait(BoundaryId(numbers | number), whose);
        }
    }

    /// Gives places to whoever can have one, in at most so many turns. Tells whose they are.
    fn give(places: &mut Places, turns: usize) -> Vec<(u32, u32)> {
        let mut given = Vec::new();
        for _ in 0..turns {
            let Some(owner) = places.next() else {
                break;
            };
            if places.full(owner).is_some() {
                places.stay(owner);
                continue;
            }
            let Prefix { client, customer } = places.waiting[&owner];
            given.push((client, customer));
            places.take(owner, GatewayId(owner.0));
        }
        given
    }

    #[test]
    fn a_client_with_very_many_owners_leaves_room_for_another() {
        let mut places = Places::default();
        for customer in 1..=1_000 {
            crowd(&mut places, whose(1, customer), 10);
        }
        assert_eq!(give(&mut places, 1_000).len(), MOST_OF_CLIENT);
        crowd(&mut places, whose(2, 1), 1_000);
        crowd(&mut places, whose(3, 1), 1_000);
        let given = give(&mut places, 1_000);
        assert_eq!(given.len(), MOST - MOST_OF_CLIENT);
        for client in [2, 3] {
            let own = given.iter().filter(|given| **given == (client, 1));
            assert_eq!(own.count(), MOST_OF_CUSTOMER);
        }
        assert_eq!(give(&mut places, 100), []);

        // Whoever ends leaves a place, and not to those who have enough.
        places.ended(GatewayId(2 << 48 | 1 << 32));
        crowd(&mut places, whose(4, 1), 1);
        assert_eq!(give(&mut places, 10).len(), 1);
        assert_eq!(places.taken.len(), MOST);
    }

    #[test]
    fn those_who_wait_take_turns_by_client_and_by_customer() {
        let mut places = Places::default();
        crowd(&mut places, whose(1, 1), 10);
        crowd(&mut places, whose(1, 2), 10);
        crowd(&mut places, whose(2, 1), 10);
        let right = [(1, 1), (2, 1), (1, 2), (2, 1)];
        assert_eq!(give(&mut places, 8), [right, right].concat());
    }

    #[test]
    fn an_heir_is_the_next_of_its_customer_once_the_place_is_free() {
        let mut places = Places::default();
        let own = whose(1, 1);
        crowd(&mut places, own, 1_000);
        assert_eq!(give(&mut places, 1_000).len(), MOST_OF_CUSTOMER);
        let heir = places.next().unwrap();
        assert_eq!(places.full(heir), Some(Full::Customer(own)));
        let gateway = *places.taken.keys().next().unwrap();
        places.inherit(heir, gateway);
        // It still has its place, and the heir isn't asked again.
        assert!(places.is_waiting(heir));
        let next = places.next().unwrap();
        assert!(next != heir && places.full(next).is_some());
        places.stay(next);
        places.ended(gateway);
        assert_eq!(places.next(), Some(heir));
        assert_eq!(places.full(heir), None);
    }
}
