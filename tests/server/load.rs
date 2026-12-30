//! How long messages take, and how many of them three machines on one computer can take.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::agents::{COUNTS, PROGRAM, Told, WRITES, heard, put_program, tell, with_javascript};
use super::machines::Machines;
use super::people::People;
use super::{Needs, Test};

mod there;

use there::There;

pub(crate) const TESTS: &[Test] = &[
    (
        "how_long_messages_take",
        Needs::Quiet,
        || match There::named() {
            Some(there) => there.measure(),
            None => measure(&mut Machines::start(3), COUNTS),
        },
    ),
    ("how_long_messages_to_javascript_take", Needs::Quiet, || {
        measure(&mut with_javascript(3), WRITES);
    }),
];

const AGENTS: u64 = 1_000;
const CLIENTS: [usize; 5] = [1, 4, 16, 64, 256];
const LASTS: Duration = Duration::from_secs(5);

/// Each client sends a message, waits until it is accepted, and sends the next.
fn measure(machines: &mut Machines, program: &str) {
    let mut people = People::new(machines, 1);
    put_program(machines, &mut people, PROGRAM, program);
    let mut told = Told::new();
    for agent in 0..AGENTS {
        tell(machines, &mut people, &mut told, agent);
    }
    people.wait(machines);
    heard(machines, &people, &told);
    for clients in CLIENTS {
        let start = Instant::now();
        let mut asked = BTreeMap::new();
        let mut waits = Vec::new();
        let mut last = 0;
        while start.elapsed() < LASTS {
            while people.open_count() < clients {
                last += 1;
                let now = Instant::now();
                let request = tell(machines, &mut people, &mut told, last % AGENTS);
                asked.insert(request, now);
            }
            let accepted = people.hear_next(machines);
            waits.extend(
                accepted
                    .and_then(|it| asked.remove(&it))
                    .map(|it| it.elapsed()),
            );
        }
        let accepted = rate(waits.len(), start);
        people.wait(machines);
        heard(machines, &people, &told);
        let turns = rate(waits.len(), start);
        let waits = spread(waits);
        println!(
            "{clients} clients: {waits}, {accepted} accepted a second, {turns} with their turns"
        );
    }
}

fn spread(mut waits: Vec<Duration>) -> String {
    waits.sort_unstable();
    let at = |percent: usize| waits[waits.len() * percent / 100];
    format!("p50 {:?}, p99 {:?}", at(50), at(99))
}

fn rate(count: usize, since: Instant) -> u128 {
    let count = u128::try_from(count).unwrap();
    count * 1_000 / since.elapsed().as_millis()
}
