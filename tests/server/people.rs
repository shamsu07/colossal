//! People who ask any machine for something, ask again until they have an answer, and remember it.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use colossal_core::testing::scripts::begin;
use colossal_core::{BoundaryId, Caller, Command, Digest, Limits, Name, Request, RequestId, Time};
use colossal_node::Submission;
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng as _, SeedableRng as _};

use super::machines::{Machines, PATIENCE};
use super::wire::{Order, Outcome, Report, Wish};

/// How long someone waits before asking another machine.
const AGAIN: Duration = Duration::from_secs(3);

/// Milliseconds since 1970.
pub(crate) fn now() -> Time {
    let passed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    Time(passed.as_millis().try_into().unwrap())
}

pub(crate) struct People {
    last: u64,
    /// What isn't answered yet, by the number of the request.
    open: BTreeMap<u64, Open>,
    /// The record that accepted each request.
    accepted: BTreeMap<u64, u64>,
    /// The boundaries that they made, each named by the number of its request.
    boundaries: u64,
    random: ChaCha20Rng,
    /// The longest time in which nothing was accepted, although nothing happened to the machines.
    pub(crate) longest_wait: Duration,
    /// How often they heard that the disks are full.
    pub(crate) turned_away: u32,
    /// When something was accepted or happened to a machine last.
    last_event: Instant,
}

struct Open {
    submission: Submission,
    /// When to ask another machine.
    again: Instant,
}

impl People {
    /// They begin with the outermost boundary.
    pub(crate) fn new(machines: &mut Machines, seed: u64) -> Self {
        let mut people = Self {
            last: 0,
            open: BTreeMap::new(),
            accepted: BTreeMap::new(),
            boundaries: 0,
            random: ChaCha20Rng::seed_from_u64(seed),
            longest_wait: Duration::ZERO,
            turned_away: 0,
            last_event: Instant::now(),
        };
        people.ask(machines, begin());
        people.wait(machines);
        people.longest_wait = Duration::ZERO;
        people
    }

    /// Something has just happened to a machine, so that they may have to wait anew.
    pub(crate) fn has_happened(&mut self) {
        self.last_event = Instant::now();
    }

    /// Asks a random machine for this. Returns the number of the request.
    pub(crate) fn ask(&mut self, machines: &mut Machines, command: Command) -> u64 {
        self.last += 1;
        let request = Request {
            caller: Caller::FIRST,
            id: RequestId {
                made: now(),
                nonce: self.last,
            },
            digest: Digest([0; 32]),
        };
        let submission = Submission { request, command };
        self.send(machines, self.last, &submission);
        let again = Instant::now() + AGAIN;
        self.open.insert(self.last, Open { submission, again });
        self.last
    }

    fn send(&mut self, machines: &mut Machines, number: u64, submission: &Submission) {
        if let Some(machine) = self.choose(&machines.awake()) {
            let wish = Wish::Submit(Box::new(submission.clone()));
            machines.tell(machine, &Order { number, wish });
        }
    }

    pub(crate) fn choose(&mut self, from: &[u16]) -> Option<u16> {
        let count = u64::try_from(from.len()).unwrap();
        let place = self.random.next_u64().checked_rem(count)?;
        from.get(usize::try_from(place).unwrap()).copied()
    }

    /// A time from the first to the last of these, in milliseconds.
    pub(crate) fn time_between(&mut self, first: u64, last: u64) -> Duration {
        Duration::from_millis(first + self.random.next_u64() % (last - first))
    }

    /// Has so many boundaries on their way at any time.
    pub(crate) fn make_boundaries(&mut self, machines: &mut Machines, at_once: usize) {
        while self.open.len() < at_once {
            let name = Name((self.last + 1).to_string());
            let command = Command::MakeBoundary {
                parent: BoundaryId::OUTERMOST,
                name,
                limits: Limits::NONE,
            };
            self.ask(machines, command);
            self.boundaries += 1;
        }
    }

    /// Hears what the machines say within this time, and asks again where there is no answer.
    pub(crate) fn go_on(&mut self, machines: &mut Machines, within: Duration) {
        let end = Instant::now() + within;
        while let Some(left) = end.checked_duration_since(Instant::now())
            && let Some((_, report)) = machines.hear(left)
        {
            self.hear(report);
            if self.open.is_empty() {
                break;
            }
        }
        self.ask_again(machines);
    }

    /// Hears what one machine says next. Returns the number of a request that was accepted.
    pub(crate) fn hear_next(&mut self, machines: &mut Machines) -> Option<u64> {
        let next = machines.hear(AGAIN);
        self.ask_again(machines);
        self.hear(next?.1)
    }

    fn ask_again(&mut self, machines: &mut Machines) {
        let now = Instant::now();
        let late: Vec<_> = self
            .open
            .iter_mut()
            .filter(|(_, open)| now >= open.again)
            .map(|(number, open)| {
                open.again = now + AGAIN;
                (*number, open.submission.clone())
            })
            .collect();
        for (number, submission) in late {
            self.send(machines, number, &submission);
        }
    }

    /// Returns the number of a request that was accepted.
    fn hear(&mut self, Report { number, outcome }: Report) -> Option<u64> {
        match outcome {
            Outcome::Accepted(record) => {
                let now = Instant::now();
                let wait = now.duration_since(self.last_event);
                self.longest_wait = self.longest_wait.max(wait);
                self.last_event = now;
                self.open.remove(&number);
                let earlier = self.accepted.insert(number, record);
                assert!(
                    earlier.is_none_or(|earlier| earlier == record),
                    "request {number} was accepted in {earlier:?} and {record}"
                );
                Some(number)
            }
            Outcome::AskAgain | Outcome::Full => {
                self.turned_away += u32::from(outcome == Outcome::Full);
                // Not at once, or they would do nothing else until there is a leader.
                if let Some(open) = self.open.get_mut(&number) {
                    open.again = Instant::now() + Duration::from_millis(100);
                }
                None
            }
            Outcome::Refused(why) => panic!("request {number} was refused: {why}"),
            Outcome::Boundaries(_)
            | Outcome::Hash(_)
            | Outcome::Prepared(_)
            | Outcome::Lists(_)
            | Outcome::Money(_)
            | Outcome::Description(_)
            | Outcome::Sealed(_) => {
                panic!("nobody asked for {outcome:?}")
            }
        }
    }

    /// Waits until everything that they asked for is accepted.
    pub(crate) fn wait(&mut self, machines: &mut Machines) {
        let start = Instant::now();
        while !self.open.is_empty() {
            assert!(start.elapsed() < PATIENCE, "{} are open", self.open.len());
            self.go_on(machines, Duration::from_millis(50));
        }
    }

    /// Asks no more for what wasn't accepted.
    pub(crate) fn give_up(&mut self) {
        self.open.clear();
    }

    /// How many requests have no answer yet.
    pub(crate) fn open_count(&self) -> usize {
        self.open.len()
    }

    /// The record that accepted a request.
    pub(crate) fn record(&self, request: u64) -> u64 {
        self.accepted[&request]
    }

    /// How long a machine may take to know everything. One that was away may need a copy of the state
    /// first, which takes a debug build a tenth of a millisecond for each request.
    pub(crate) fn patience(&self) -> Duration {
        PATIENCE + Duration::from_millis(self.last)
    }

    /// Checks that each machine has every boundary, made by the record that they were told.
    pub(crate) fn check_boundaries(&mut self, machines: &mut Machines) {
        let made: Vec<_> = self.accepted.iter().skip(1).collect();
        let made: Vec<_> = made.into_iter().map(|(name, it)| (*name, *it)).collect();
        assert_eq!(u64::try_from(made.len()).unwrap(), self.boundaries);
        let patience = self.patience();
        for id in machines.all() {
            let start = Instant::now();
            ask_within(machines, id, patience, || Wish::FindBoundaries(Vec::new()));
            println!("machine {id} is there after {:?}", start.elapsed());
            for made in made.chunks(1_000) {
                let names = made.iter().map(|(name, _)| Name(name.to_string()));
                let wish = || Wish::FindBoundaries(names.clone().collect());
                let expected = made.iter().map(|(_, record)| Some(*record)).collect();
                assert_eq!(ask_one(machines, id, wish), Outcome::Boundaries(expected));
            }
        }
        println!("{} boundaries on every machine", made.len());
    }
}

/// Asks this machine until it knows.
pub(crate) fn ask_one(machines: &mut Machines, id: u16, wish: impl Fn() -> Wish) -> Outcome {
    ask_within(machines, id, PATIENCE, wish)
}

pub(crate) fn ask_within(
    machines: &mut Machines,
    id: u16,
    patience: Duration,
    wish: impl Fn() -> Wish,
) -> Outcome {
    let start = Instant::now();
    let (mut refusals, mut silences) = (0, 0);
    while start.elapsed() < patience {
        let number = machines.next_question();
        let order = Order {
            number,
            wish: wish(),
        };
        machines.tell(id, &order);
        loop {
            let Some((_, report)) = machines.hear(AGAIN) else {
                silences += 1;
                break;
            };
            // The others are to questions that were asked again before the answer came.
            if report.number == number {
                if report.outcome != Outcome::AskAgain {
                    return report.outcome;
                }
                refusals += 1;
                break;
            }
        }
    }
    panic!("machine {id} said to ask again {refusals} times and nothing {silences} times");
}
