//! The agents that wait for a job. Clients take turns, and so do the customers of each: the next job is
//! for whoever has the fewest out, and among equals for whoever has waited longest. So those with many
//! agents or slow ones get what the others leave, and boundaries further down bring nobody more.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use colossal_core::{AgentRef, Prefix};

#[derive(Debug, Default)]
pub(super) struct Queue {
    all: Share,
    /// Counts what happens, to tell what was first.
    clock: u64,
}

/// What all have together, or a client, or one of its customers.
#[derive(Debug, Default)]
struct Share {
    rank: Rank,
    /// The clients or customers inside, by their numbers. Each has a job out or waits for one.
    inside: BTreeMap<u32, Share>,
    /// Those of them that wait for a job. The first one is next.
    waiting: BTreeSet<(Rank, u32)>,
    /// A customer's agents that wait, in the order in which they came.
    agents: VecDeque<AgentRef>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    /// How many jobs are out.
    jobs: usize,
    /// When it got the last one, or began to wait.
    since: u64,
}

impl Queue {
    pub(super) fn push(&mut self, agent: AgentRef) {
        self.clock += 1;
        self.all.push(&numbers(agent), agent, self.clock);
    }

    /// Takes the agent that gets the next job. That is out until it [ends](Self::end).
    pub(super) fn pop(&mut self) -> Option<AgentRef> {
        self.clock += 1;
        self.all.pop(self.clock)
    }

    pub(super) fn end(&mut self, agent: AgentRef) {
        self.all.end(&numbers(agent));
    }
}

fn numbers(agent: AgentRef) -> [u32; 2] {
    let Prefix { client, customer } = agent.id.prefix();
    [client, customer]
}

impl Share {
    fn is_waiting(&self) -> bool {
        !(self.waiting.is_empty() && self.agents.is_empty())
    }

    fn push(&mut self, numbers: &[u32], agent: AgentRef, now: u64) {
        if !self.is_waiting() {
            self.rank.since = now;
        }
        match numbers {
            [] => self.agents.push_back(agent),
            [first, rest @ ..] => self.change(*first, |share| share.push(rest, agent, now)),
        }
    }

    fn pop(&mut self, now: u64) -> Option<AgentRef> {
        let agent = match self.waiting.first() {
            Some(&(_, next)) => self.change(next, |share| share.pop(now)),
            None => self.agents.pop_front(),
        }?;
        self.rank.jobs += 1;
        self.rank.since = now;
        Some(agent)
    }

    fn end(&mut self, numbers: &[u32]) {
        self.rank.jobs -= 1;
        if let [first, rest @ ..] = numbers {
            self.change(*first, |share| share.end(rest));
        }
    }

    /// Changes one of those inside, and puts it where it belongs then.
    fn change<T>(&mut self, number: u32, change: impl FnOnce(&mut Self) -> T) -> T {
        let share = self.inside.entry(number).or_default();
        self.waiting.remove(&(share.rank, number));
        let result = change(share);
        if share.is_waiting() {
            self.waiting.insert((share.rank, number));
        } else if share.rank.jobs == 0 {
            self.inside.remove(&number);
        }
        result
    }
}

#[cfg(any(test, feature = "faults"))]
mod invariants {
    use super::{BTreeSet, Queue, Share};

    impl Queue {
        /// How many agents wait, and how many jobs are out.
        pub(in crate::work) fn count(&self) -> (usize, usize) {
            (self.all.check(), self.all.rank.jobs)
        }
    }

    impl Share {
        fn check(&self) -> usize {
            let waiting = self.inside.iter().filter(|(_, share)| share.is_waiting());
            let waiting: BTreeSet<_> = waiting.map(|(id, share)| (share.rank, *id)).collect();
            assert_eq!(self.waiting, waiting, "whoever waits is in line");
            let is_there = |share: &Self| share.is_waiting() || share.rank.jobs > 0;
            assert!(self.inside.values().all(is_there), "nobody is left behind");
            if !self.inside.is_empty() {
                let jobs: usize = self.inside.values().map(|share| share.rank.jobs).sum();
                assert_eq!(self.rank.jobs, jobs, "jobs that are out");
            }
            let inside: usize = self.inside.values().map(Self::check).sum();
            inside + self.agents.len()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::iter;
    use std::time::Instant;

    use colossal_core::testing::Dice;
    use colossal_core::{AgentId, RecordNumber};

    use super::*;

    fn agent(client: u32, customer: u32, number: u64) -> AgentRef {
        let numbers = u128::from(client) << 96 | u128::from(customer) << 64;
        AgentRef {
            id: AgentId(numbers | u128::from(number)),
            birth: RecordNumber(1),
        }
    }

    /// So many agents of one customer, who wait.
    fn crowd(queue: &mut Queue, client: u32, customer: u32, agents: u64) {
        for number in 0..agents {
            queue.push(agent(client, customer, number));
        }
    }

    /// Runs so many jobs one after the other, and tells whose they were.
    fn run(queue: &mut Queue, jobs: usize) -> Vec<(u32, u32)> {
        let one = |_| {
            let agent = queue.pop().unwrap();
            queue.end(agent);
            let Prefix { client, customer } = agent.id.prefix();
            (client, customer)
        };
        (0..jobs).map(one).collect()
    }

    #[test]
    fn clients_take_turns_and_so_do_the_customers_of_each() {
        let mut queue = Queue::default();
        crowd(&mut queue, 1, 1, 100);
        crowd(&mut queue, 1, 2, 100);
        crowd(&mut queue, 2, 1, 100);
        let turns = run(&mut queue, 8);
        let right = [(1, 1), (2, 1), (1, 2), (2, 1)];
        assert_eq!(turns, [right, right].concat());
    }

    #[test]
    fn whoever_has_slow_jobs_out_leaves_the_next_ones_to_the_others() {
        let mut queue = Queue::default();
        crowd(&mut queue, 1, 1, 100);
        let slow: Vec<_> = (0..3).map(|_| queue.pop().unwrap()).collect();
        crowd(&mut queue, 2, 1, 5);
        assert_eq!(run(&mut queue, 5), [(2, 1); 5]);
        assert_eq!(run(&mut queue, 1), [(1, 1)]);
        for agent in slow {
            queue.end(agent);
        }
        assert_eq!(queue.count(), (96, 0));
    }

    /// One whose agents get ready again and again is a newcomer each time.
    #[test]
    fn whoever_comes_back_goes_behind_those_who_waited() {
        let mut queue = Queue::default();
        crowd(&mut queue, 1, 1, 1);
        crowd(&mut queue, 2, 1, 1);
        crowd(&mut queue, 3, 1, 100);
        let mut turns = Vec::new();
        for _ in 0..9 {
            let agent = queue.pop().unwrap();
            queue.end(agent);
            let client = agent.id.prefix().client;
            if client != 3 {
                queue.push(agent);
            }
            turns.push(client);
        }
        assert_eq!(turns, [1, 2, 3, 1, 2, 3, 1, 2, 3]);
    }

    #[test]
    fn nobody_is_forgotten_or_left_behind() {
        let mut dice = Dice(1);
        let mut queue = Queue::default();
        let (mut waiting, mut out) = (BTreeSet::new(), Vec::new());
        for number in 0..5_000 {
            match dice.roll(5) {
                0 | 1 => {
                    let [client, customer] = [0; 2].map(|_: u8| dice.pick(&[0, 1, 2]));
                    let agent = agent(client, customer, number);
                    queue.push(agent);
                    waiting.insert(agent);
                }
                2 | 3 => match queue.pop() {
                    Some(agent) => {
                        assert!(waiting.remove(&agent));
                        out.push(agent);
                    }
                    None => assert!(waiting.is_empty()),
                },
                _ => {
                    if let Some(agent) = out.pop() {
                        queue.end(agent);
                    }
                }
            }
            assert_eq!(queue.count(), (waiting.len(), out.len()));
        }
        out.extend(iter::from_fn(|| queue.pop()));
        for agent in out {
            queue.end(agent);
        }
        assert!(queue.all.inside.is_empty());
    }

    /// `cargo test --release -p colossal-node --lib cost_of_turns -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn cost_of_turns() {
        const AGENTS: u32 = 100_000;
        for (clients, customers) in [(1, 1), (100, 100), (1, 10_000), (10_000, 1)] {
            let mut queue = Queue::default();
            let start = Instant::now();
            for number in 0..AGENTS {
                let place = number % (clients * customers);
                let agent = agent(place / customers, place % customers, number.into());
                queue.push(agent);
            }
            let pushed = start.elapsed() / AGENTS;
            let start = Instant::now();
            for _ in 0..10 * AGENTS {
                let agent = queue.pop().unwrap();
                queue.end(agent);
                queue.push(agent);
            }
            let each = start.elapsed() / (10 * AGENTS);
            println!(
                "{clients} clients with {customers} customers: {pushed:?} to wait, {each:?} for a job"
            );
        }
    }
}
