//! People talk to agents through any of three machines, over HTTP, while the machines, their doors,
//! workers and gateways die.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::client::Message;
use super::providers::{Call, Providers};
use super::town::Town;
use crate::Test;
use crate::client::{PATIENCE, answer, wait_until};
use crate::faults::{Faults, setting};
use crate::machines::Machines;

pub(crate) const TESTS: &[Test] = tests![people_are_answered_once_while_everything_dies];

const TALKERS: usize = 12;
const LISTENERS: usize = 6;
/// What the model says in the end.
const REPLY: &str = "thought";
/// What it says meanwhile, in parts of one digit.
const WORDS: &str = "0123456789";
/// A machine that says nothing for so long may be frozen.
const SILENCE: Duration = Duration::from_secs(3);

/// What someone needs who asks one machine after the other.
#[derive(Clone, Copy)]
struct Way<'a> {
    doors: [SocketAddr; 3],
    key: &'a str,
    is_over: &'a AtomicBool,
}

fn people_are_answered_once_while_everything_dies() {
    let mut town = Town::on(Machines::start(3));
    town.furnish();
    let Town {
        ref mut machines,
        ref mut people,
        providers,
        ref key,
        ..
    } = town;
    let is_over = AtomicBool::new(false);
    let way = Way {
        doors: [1, 2, 3].map(|id| machines.door(id)),
        key,
        is_over: &is_over,
    };
    let mut faults = Faults::new(Duration::from_secs(setting("COLOSSAL_SECONDS", 15)));
    let is_quiet = AtomicBool::new(false);
    let said = thread::scope(|scope| {
        let is_quiet = &is_quiet;
        scope.spawn(move || think(&providers, is_quiet));
        let talkers = (0..TALKERS).map(|number| scope.spawn(move || talk(way, number)));
        let talkers: Vec<_> = talkers.collect();
        let listeners = (0..LISTENERS).map(|number| scope.spawn(move || listen(way, number)));
        let listeners: Vec<_> = listeners.collect();
        while faults.go_on(machines, people) {
            thread::sleep(Duration::from_millis(5));
        }
        is_over.store(true, Ordering::Relaxed);
        let said = talkers.into_iter().chain(listeners);
        let said: Vec<_> = said.map(thread::ScopedJoinHandle::join).collect();
        is_quiet.store(true, Ordering::Relaxed);
        said
    });
    let said: Vec<Said> = said.into_iter().map(Result::unwrap).collect();
    let sum = |count: fn(&Said) -> usize| said.iter().map(count).sum::<usize>();
    println!(
        "{} messages, sent {} times, {} words heard with {} gaps, {faults}",
        sum(|said| said.replies.len()),
        sum(|said| said.times),
        sum(|said| said.words),
        sum(|said| said.gaps),
    );
    for said in &said {
        assert!(!said.replies.is_empty(), "{} did nothing", said.agent);
        check(way, said);
    }
}

/// What became of one person's messages, all to the same agent.
#[derive(Debug)]
struct Said {
    agent: String,
    /// The reply to each message.
    replies: Vec<String>,
    /// How often they were sent, all together.
    times: usize,
    /// What the models said to them, and how often some of it was missing.
    words: usize,
    gaps: usize,
}

impl Said {
    fn to(agent: String) -> Self {
        Self {
            agent,
            replies: Vec::new(),
            times: 0,
            words: 0,
            gaps: 0,
        }
    }
}

/// The agent had a turn for each message, and replied what its person heard.
fn check(way: Way<'_>, said: &Said) {
    let look = |path: &str| {
        let path = format!("/v1/agents/{}{path}", said.agent);
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            way.key
        );
        let mut seen = None;
        // The door may only just have begun again.
        wait_until(|| {
            let heard = answer(way.doors[0], request.as_bytes(), SILENCE);
            seen = heard.starts_with("HTTP/1.1 200").then(|| body(&heard));
            seen.is_some()
        });
        seen.flatten().unwrap()
    };
    assert_eq!(look("")["turn"], said.replies.len(), "{}", said.agent);
    let turns = look("/turns");
    let turns = turns["items"].as_array().unwrap().iter();
    let turns: Vec<_> = turns.map(|turn| turn["reply"].as_str().unwrap()).collect();
    let last = said.replies.iter().rev().take(turns.len());
    assert!(last.eq(&turns), "{}: {turns:?}", said.agent);
}

/// The JSON of an answer, if all of it arrived.
fn body(heard: &str) -> Option<Value> {
    serde_json::from_str(heard.split_once("\r\n\r\n")?.1).ok()
}

fn talk(way: Way<'_>, number: usize) -> Said {
    let mut said = Said::to(format!("talker-{number}"));
    while !way.is_over.load(Ordering::Relaxed) {
        let text = format!("number {}", said.replies.len());
        let message = Message::new(&said.agent, &text).bytes(way.key, "?wait=1", "");
        let reply = until_answered(way, &message, &mut said, body);
        assert_eq!(reply, format!("you said: {text}"));
        said.replies.push(reply);
    }
    said
}

fn listen(way: Way<'_>, number: usize) -> Said {
    let mut said = Said::to(format!("listener-{number}"));
    while !way.is_over.load(Ordering::Relaxed) {
        let message = Message::new(&said.agent, "think");
        let message = message.bytes(way.key, "", "Accept: text/event-stream\r\n");
        let (mut words, mut gaps) = (0, 0);
        let reply = until_answered(way, &message, &mut said, |heard| {
            let mut stream = Stream {
                place: Some(0),
                words: 0,
                gaps: 0,
            };
            let last = events(heard).filter_map(|(name, data)| stream.hear(name, data));
            let last = last.last();
            words += stream.words;
            gaps += stream.gaps;
            last
        });
        assert_eq!(reply, REPLY);
        said.words += words;
        said.gaps += gaps;
        said.replies.push(reply);
    }
    said
}

/// Sends a message to one machine after the other until one has the reply. `read` finds how the
/// request stands, or what is wrong, in what came back, if all of that arrived.
fn until_answered(
    way: Way<'_>,
    message: &[u8],
    said: &mut Said,
    mut read: impl FnMut(&str) -> Option<Value>,
) -> String {
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < PATIENCE, "{} waits forever", said.agent);
        let door = way.doors[said.times % way.doors.len()];
        said.times += 1;
        let Some(heard) = read(&answer(door, message, SILENCE)) else {
            // There may be no machine at all, or none with a door.
            thread::sleep(Duration::from_millis(20));
            continue;
        };
        match (heard["state"].as_str(), heard["error"]["code"].as_str()) {
            (Some("answered"), None) => return heard["reply"].as_str().unwrap().to_owned(),
            (Some("waiting"), None) => {}
            (None, Some("ask_again" | "busy")) => thread::sleep(Duration::from_millis(20)),
            _ => panic!("{}: {heard}", said.agent),
        }
    }
}

/// The names and data of the events that arrived whole.
fn events(heard: &str) -> impl Iterator<Item = (&str, Value)> {
    let whole = heard.rfind("\n\n").map_or("", |end| &heard[..end]);
    whole.split("\n\n").filter_map(|event| {
        let mut lines = event.lines();
        let name = lines.find_map(|line| line.strip_prefix("event: "))?;
        let data = lines.find_map(|line| line.strip_prefix("data: "))?;
        Some((name, serde_json::from_str(data).unwrap()))
    })
}

/// What one stream says of a call.
struct Stream {
    /// The place of the next word, or None if some are missing before it.
    place: Option<usize>,
    words: usize,
    gaps: usize,
}

impl Stream {
    /// Returns how the request stands, if the event says so.
    fn hear(&mut self, name: &str, data: Value) -> Option<Value> {
        match name {
            "request" | "error" => return Some(data),
            "again" => self.place = Some(0),
            "missed" => {
                self.place = None;
                self.gaps += 1;
            }
            "text" => {
                let text = data["text"].as_str().unwrap();
                let place = WORDS.find(text).unwrap();
                assert!(
                    self.place.is_none_or(|expected| expected == place),
                    "{text} comes instead of {:?}, and nothing says that words are missing",
                    self.place
                );
                self.place = Some(place + text.len());
                self.words += text.len();
            }
            other => panic!("{other}: {data}"),
        }
        None
    }
}

/// Answers calls until nobody makes any more.
fn think(providers: &Providers, is_quiet: &AtomicBool) {
    thread::scope(|scope| {
        while !is_quiet.load(Ordering::Relaxed) {
            if let Some(call) = providers.call_within(Duration::from_millis(50)) {
                scope.spawn(|| speak(call));
            }
        }
    });
}

fn speak(mut call: Call) {
    for word in WORDS.split_inclusive(|_| true) {
        call.say(word);
        thread::sleep(Duration::from_millis(20));
    }
    call.answer(REPLY);
}
