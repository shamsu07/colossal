//! What a round of the loop costs while all places for gateways are taken and very many owners wait for
//! one: `cargo test --release --lib rounds_while_owners_wait -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use colossal_core::testing::scripts::{PRICE, PROVIDER, TOP, provider, thinker};
use colossal_core::{BoundaryId, Command, Limits, Price, RecordNumber, Tool};
use colossal_node::Answer;
use rustix::event::{self, Timespec};

use super::Sent;
use super::tests::World;

const ROUNDS: usize = 5_000;

/// Makes owners of keys, each with an agent that calls something.
struct Crowd {
    world: World,
    made: u64,
}

impl Crowd {
    fn command(&mut self, command: Command) -> RecordNumber {
        self.made += 1;
        self.world.ask(1_000_000 + self.made, command);
        let answer = self.world.answer.take();
        let Some(Answer::Done(record)) = answer else {
            panic!("{answer:?}");
        };
        record
    }

    fn boundary(&mut self, parent: BoundaryId) -> BoundaryId {
        let name = format!("b{}", self.made);
        let record = self.command(Command::MakeBoundary {
            parent,
            name: name.as_str().into(),
            limits: Limits::NONE,
        });
        BoundaryId::made_by(record, 0)
    }

    /// Clients with so many customers each, and those with so many owners.
    fn grow(&mut self, clients: usize, customers: usize, owners: usize) {
        for _ in 0..clients {
            let client = self.boundary(TOP);
            for _ in 0..customers {
                let customer = self.boundary(client);
                for _ in 0..owners {
                    self.owner(customer);
                }
            }
        }
    }

    fn owner(&mut self, customer: BoundaryId) {
        let boundary = self.boundary(customer);
        self.command(Command::PutTool {
            boundary,
            name: PROVIDER.into(),
            tool: Tool {
                key: None,
                price: Price::Fixed(PRICE),
                ..provider()
            },
        });
        self.world.act(self.made, boundary, thinker);
    }

    fn measure(&mut self, what: &str) {
        let (mut rounds, mut looks) = (Vec::new(), Vec::new());
        for _ in 0..ROUNDS {
            let start = Instant::now();
            let mut fds: Vec<_> = self.world.calls.poll_fds().collect();
            event::poll(&mut fds, Some(&Timespec::default())).unwrap();
            looks.push(start.elapsed());
            let start = Instant::now();
            self.world.go_on();
            rounds.push(start.elapsed());
        }
        let calls = &self.world.calls;
        println!(
            "{what}: {} calls, a round {}, asking the system for news {}",
            calls.sent.len(),
            middle_and_end(rounds),
            middle_and_end(looks),
        );
    }
}

fn middle_and_end(mut times: Vec<Duration>) -> String {
    times.sort_unstable();
    let at = |percent: usize| times[times.len() * percent / 100];
    format!("p50 {:?} and p99 {:?}", at(50), at(99))
}

#[test]
#[ignore = "a measurement: run it with --release --ignored --nocapture"]
fn rounds_while_owners_wait() {
    let world = World::new();
    let mut crowd = Crowd { world, made: 0 };
    crowd.measure("no gateway");
    // As many as may have one. Each round starts some of them.
    crowd.grow(2, 2, 125);
    for _ in 0..500 {
        crowd.world.go_on();
    }
    let sent = crowd.world.calls.sent.values();
    let out = sent.filter(|sent| matches!(sent, Sent::Out { .. })).count();
    assert_eq!(out, 500);
    crowd.measure("500 gateways that are busy, and nobody waits");
    crowd.grow(1, 1, 1_000);
    crowd.measure("1,000 owners of one customer wait");
    crowd.grow(10, 10, 90);
    crowd.measure("9,000 more of 100 customers wait");
}
