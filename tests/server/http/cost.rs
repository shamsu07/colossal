//! How long a message takes from someone's request over HTTP to the agent's reply.

use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::town::Town;
use crate::agents::with_javascript;
use crate::client::Client;
use crate::machines::Machines;
use crate::{Needs, Test};

pub(crate) const TESTS: &[Test] = &[
    ("how_long_replies_over_http_take", Needs::Quiet, || {
        for count in [1, 3] {
            let town = Town::on(Machines::start(count));
            town.put_program();
            measure(&town, count);
        }
    }),
    (
        "how_long_replies_from_javascript_over_http_take",
        Needs::Quiet,
        || {
            for count in [1, 3] {
                let town = Town::on(with_javascript(count));
                let put = town.client().put("/v1/programs/assistant", ECHO);
                put.expect(200);
                measure(&town, count);
            }
        },
    ),
];

const ECHO: &str =
    r#"process.getBuiltinModule("colossal").agent(async (message) => "you said: " + message);"#;
const LASTS: Duration = Duration::from_secs(5);

/// Everyone talks to an agent of their own, through one machine after the other.
fn measure(town: &Town, count: u16) {
    for clients in [1, 4, 16, 64] {
        let doors = (1..=count).map(|id| town.machines.door(id));
        let mut waits = thread::scope(|scope| {
            let clients = doors
                .cycle()
                .take(clients)
                .enumerate()
                .map(|(number, door)| {
                    let mut client = Client::new(door, &town.key);
                    scope.spawn(move || talk(&mut client, number))
                });
            let clients: Vec<_> = clients.collect();
            let waits = clients.into_iter().flat_map(|it| it.join().unwrap());
            waits.collect::<Vec<_>>()
        });
        waits.sort_unstable();
        let at = |percent: usize| waits[waits.len() * percent / 100];
        println!(
            "{count} machines, {clients} clients: p50 {:?}, p99 {:?}, {} replies a second",
            at(50),
            at(99),
            waits.len() / usize::try_from(LASTS.as_secs()).unwrap(),
        );
    }
}

/// Sends one message after the other. Returns how long each took to its reply, but for the first,
/// which makes the agent.
fn talk(client: &mut Client, number: usize) -> Vec<Duration> {
    let path = format!("/v1/agents/a{number}/messages?wait=30");
    let body = json!({"text": "hello", "program": "assistant"}).to_string();
    let mut say = || {
        let start = Instant::now();
        let reply = client.post(&path, &body).expect(200);
        assert_eq!(reply["reply"], "you said: hello");
        start.elapsed()
    };
    say();
    let start = Instant::now();
    let mut waits = Vec::new();
    while start.elapsed() < LASTS {
        waits.push(say());
    }
    waits
}
