//! The same of a cluster that someone else started, over HTTP, since its doors are the only way in.
//!
//! `COLOSSAL_LOAD_DOORS` has the addresses of the doors that the clients send to, with commas between them.
//! `COLOSSAL_KEY`, with every right, and `COLOSSAL_CA` are those of the command line. The programs are in
//! JavaScript, for the engine that such a cluster has.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, thread};

use serde_json::{Value, json};
use ureq::config::Config;
use ureq::http::Response;
use ureq::tls::{Certificate, RootCerts, TlsConfig};
use ureq::{Agent, Body, Error};

use super::{AGENTS, CLIENTS, LASTS, rate, spread};
use crate::agents::{ECHO, WRITES};

/// So many look at once whether all turns are over.
const WATCHERS: usize = 64;

pub(super) struct There {
    doors: Vec<String>,
    key: String,
    config: Config,
    /// The boundary in which everything is made.
    place: String,
}

/// Someone with a connection of their own.
struct Client<'a> {
    agent: Agent,
    door: &'a str,
    key: &'a str,
}

/// What the clients of one run send.
struct Talk<'a> {
    program: &'a str,
    /// How many seconds an answer may wait for the reply. With none it comes once the message is accepted.
    wait: u64,
    /// The number of the next message, of which each agent gets one after the other.
    next: AtomicU64,
}

struct Sent {
    number: u64,
    took: Duration,
    answer: Value,
}

impl There {
    /// The cluster that the surroundings name, if they do.
    pub(super) fn named() -> Option<Self> {
        let doors = env::var("COLOSSAL_LOAD_DOORS").ok()?;
        let tls = TlsConfig::builder();
        let tls = match env::var("COLOSSAL_CA") {
            Ok(path) => {
                let ca = Certificate::from_pem(&fs::read(path).unwrap()).unwrap();
                tls.root_certs(RootCerts::new_with_certs(&[ca]))
            }
            Err(_) => tls,
        };
        let config = Agent::config_builder()
            .tls_config(tls.build())
            .http_status_as_error(false)
            .proxy(None)
            .timeout_global(Some(Duration::from_mins(1)));
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        Some(Self {
            doors: doors.split(',').map(|it| it.trim().to_owned()).collect(),
            key: env::var("COLOSSAL_KEY").unwrap(),
            config: config.build(),
            place: format!("load-{}", now.as_secs()),
        })
    }

    pub(super) fn measure(&self) {
        let watchers = self.clients(WATCHERS);
        let place = &self.place;
        let boundary = json!({"name": place}).to_string();
        watchers[0].post("/v1/boundaries", &boundary);
        for (name, program) in [("writes", WRITES), ("echo", ECHO)] {
            watchers[0].put(&format!("/v1/programs/{name}?in={place}"), program);
        }
        let messages = Talk::new("writes", 0);
        let questions = Talk::new("echo", 30);
        for talk in [&messages, &questions] {
            let begun = self.send(&watchers, talk, |number| number < AGENTS);
            settle(&watchers, &begun);
        }
        for count in CLIENTS {
            let leader = watchers[0].leader();
            let clients = self.clients(count);
            let start = Instant::now();
            let sent = self.send(&clients, &messages, |_| start.elapsed() < LASTS);
            let accepted = rate(sent.len(), start);
            settle(&watchers, &sent);
            let turns = rate(sent.len(), start);
            let waits = spread(sent.iter().map(|it| it.took).collect());
            println!(
                "{count} clients, machine {leader} leads: {waits}, {accepted} accepted a second, {turns} with their turns"
            );
            let start = Instant::now();
            let sent = self.send(&clients, &questions, |_| start.elapsed() < LASTS);
            let replies = rate(sent.len(), start);
            assert!(sent.iter().all(|it| it.answer["state"] == "answered"));
            let waits = spread(sent.iter().map(|it| it.took).collect());
            println!("{count} clients, until the reply: {waits}, {replies} a second");
        }
    }

    /// They go to one door after the other, and are connected already.
    fn clients(&self, count: usize) -> Vec<Client<'_>> {
        let doors = self.doors.iter().cycle().take(count);
        let clients = doors.map(|door| Client {
            agent: self.config.new_agent(),
            door,
            key: &self.key,
        });
        clients
            .inspect(|client| drop(client.get("/v1/me")))
            .collect()
    }

    /// Each client sends a message, waits for the answer and sends the next, while this holds for its number.
    fn send(
        &self,
        clients: &[Client<'_>],
        talk: &Talk<'_>,
        goes_on: impl Fn(u64) -> bool + Sync,
    ) -> Vec<Sent> {
        let body = json!({"text": "hello", "program": talk.program}).to_string();
        let numbers = || Some(talk.next.fetch_add(1, Relaxed)).filter(|it| goes_on(*it));
        let sent = together(clients, |client| {
            let send = |number| {
                let agent = number % AGENTS;
                let (program, wait, place) = (talk.program, talk.wait, &self.place);
                let path = format!("/v1/agents/{program}-{agent}/messages?in={place}&wait={wait}");
                let start = Instant::now();
                let answer = client.post(&path, &body);
                let took = start.elapsed();
                Sent {
                    number,
                    took,
                    answer,
                }
            };
            std::iter::from_fn(numbers).map(send).collect::<Vec<_>>()
        });
        sent.into_iter().flatten().collect()
    }
}

/// Waits for the turns of these messages. An agent takes them one after the other, so its last one is enough.
fn settle(watchers: &[Client<'_>], sent: &[Sent]) {
    let mut last = BTreeMap::new();
    for sent in sent {
        let of_agent = last.entry(sent.number % AGENTS).or_insert(sent);
        if of_agent.number < sent.number {
            *of_agent = sent;
        }
    }
    let ids: Vec<_> = last.values().map(|it| it.answer["id"].as_str()).collect();
    let next = AtomicU64::new(0);
    together(watchers, |client| {
        let index = || usize::try_from(next.fetch_add(1, Relaxed)).unwrap();
        while let Some(id) = ids.get(index()) {
            let path = format!("/v1/requests/{}?wait=30", id.unwrap());
            let mut states = (0..10).map(|_| client.get(&path)["state"].clone());
            let state = states.find(|state| state != "waiting");
            assert_eq!(state.unwrap(), "answered");
        }
    });
}

/// What each client makes of this, all at the same time.
fn together<T: Send>(clients: &[Client<'_>], work: impl Fn(&Client<'_>) -> T + Sync) -> Vec<T> {
    thread::scope(|scope| {
        let work = &work;
        let threads = clients.iter().map(|it| scope.spawn(move || work(it)));
        let threads: Vec<_> = threads.collect();
        threads.into_iter().map(|it| it.join().unwrap()).collect()
    })
}

impl<'a> Talk<'a> {
    fn new(program: &'a str, wait: u64) -> Self {
        Self {
            program,
            wait,
            next: AtomicU64::new(0),
        }
    }
}

impl Client<'_> {
    fn get(&self, path: &str) -> Value {
        let request = self.agent.get(format!("{}{path}", self.door));
        read(path, request.header("authorization", self.bearer()).call())
    }

    fn post(&self, path: &str, body: &str) -> Value {
        let request = self.agent.post(format!("{}{path}", self.door));
        read(
            path,
            request.header("authorization", self.bearer()).send(body),
        )
    }

    fn put(&self, path: &str, body: &str) -> Value {
        let request = self.agent.put(format!("{}{path}", self.door));
        read(
            path,
            request.header("authorization", self.bearer()).send(body),
        )
    }

    fn bearer(&self) -> String {
        format!("Bearer {}", self.key)
    }

    /// The number of the machine that leads.
    fn leader(&self) -> Value {
        let cluster = self.get("/v1/cluster");
        let mut machines = cluster["machines"].as_array().unwrap().iter();
        let leader = machines.find(|it| it["role"] == "leads").unwrap();
        leader["machine"].clone()
    }
}

fn read(path: &str, answer: Result<Response<Body>, Error>) -> Value {
    let mut answer = answer.unwrap();
    let body = answer.body_mut().read_to_string().unwrap();
    assert!(answer.status().is_success(), "{path}: {body}");
    serde_json::from_str(&body).unwrap()
}
