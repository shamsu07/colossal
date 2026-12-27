//! Messages to agents, and their replies.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use colossal_door::RequestName;
use rustix::process::Pid;
use serde_json::{Value, json};

use super::town::Town;
use crate::Test;
use crate::client::{Client, answer, wait_until};
use crate::machines::{Child, Machines};
use crate::people::now;

pub(crate) const TESTS: &[Test] = tests![
    a_reply_can_be_fetched_later,
    a_message_that_is_sent_twice_counts_once,
    a_wait_ends_with_word_that_there_is_no_reply_yet,
    a_turn_that_fails_says_why,
    a_reply_that_waits_for_a_person_comes_when_the_turn_ends,
    a_machine_that_hears_nobody_says_to_ask_again,
    a_door_that_dies_takes_nobodys_work_with_it,
    doors_that_die_under_load_lose_and_repeat_no_message,
];

const ANNA: &str = "/v1/agents/anna/messages";

/// A town with an agent, who has said something.
fn town_with_anna() -> Town {
    let town = Town::new();
    town.furnish();
    let body = r#"{"text": "hello", "program": "assistant"}"#;
    let reply = town.client().post(&format!("{ANNA}?wait=30"), body);
    assert_eq!(reply.expect(200)["reply"], "you said: hello");
    town
}

fn text(text: &str) -> String {
    json!({"text": text}).to_string()
}

fn id(reply: &Value) -> String {
    reply["id"].as_str().unwrap().to_owned()
}

fn a_reply_can_be_fetched_later() {
    let town = town_with_anna();
    let mut client = town.client();
    let accepted = client.post(ANNA, &text("again"));
    let id = id(&accepted.expect(202));
    assert_eq!(accepted.header("idempotency-key"), Some(&*id));
    let right = json!({"id": id, "state": "answered", "reply": "you said: again"});
    for path in [
        format!("/v1/requests/{id}?wait=30"),
        format!("/v1/requests/{id}"),
    ] {
        assert_eq!(client.get(&path).expect(200), right);
    }
    let other = town.person("", "ben", &["read", "write"]);
    let mut other = Client::new(town.address, &other);
    assert_eq!(
        other.get(&format!("/v1/requests/{id}")).code(),
        "no_request"
    );
}

fn a_message_that_is_sent_twice_counts_once() {
    let town = town_with_anna();
    let mut client = town.client();
    let header = "Idempotency-Key: 0198c5f0-0000-7000-8000-000000000001";
    // It is older than an hour.
    let old = client.ask("POST", ANNA, &[header], &text("one"));
    assert_eq!((old.status, &*old.code()), (409, "request_expired"));
    let new = id(&client.post(ANNA, &text("one")).expect(202));
    let header = format!("Idempotency-Key: {new}");
    let mut ask = |body: &str| client.ask("POST", ANNA, &[&header], &text(body));
    ask("one").expect(202);
    assert_eq!(ask("two").code(), "request_reused");
    let turns = client.get("/v1/agents/anna/turns").expect(200);
    assert_eq!(turns["items"].as_array().unwrap().len(), 2, "{turns}");
}

fn a_wait_ends_with_word_that_there_is_no_reply_yet() {
    let town = town_with_anna();
    let mut client = town.client();
    let waiting = client.post(&format!("{ANNA}?wait=1"), &text("sleep"));
    let body = waiting.expect(202);
    assert_eq!(body, json!({"id": id(&body), "state": "waiting"}));
}

fn a_turn_that_fails_says_why() {
    let town = town_with_anna();
    let mut client = town.client();
    let mut fate = |message| {
        let mut fate = client
            .post(&format!("{ANNA}?wait=30"), &text(message))
            .expect(200);
        fate.as_object_mut().unwrap().remove("id");
        fate
    };
    let threw = json!({"state": "failed", "why": "threw", "reason": "TypeError: x is undefined"});
    assert_eq!(fate("throw"), threw);
    assert_eq!(fate("break")["why"], "broke");
}

fn a_reply_that_waits_for_a_person_comes_when_the_turn_ends() {
    let town = town_with_anna();
    let mut waiting = town.client();
    waiting.send(
        "POST",
        &format!("{ANNA}?wait=30"),
        &[],
        &text("ask how many?"),
    );
    let mut client = town.client();
    let mut question = Value::Null;
    wait_until(|| {
        let agent = client.get("/v1/agents/anna").expect(200);
        question = agent.pointer("/waits/0").cloned().unwrap_or_default();
        question.is_object()
    });
    assert_eq!(question["text"], "how many?");
    let path = format!("/v1/questions/{}", question["question"].as_str().unwrap());
    client.post(&path, &text("seven")).expect(200);
    assert_eq!(waiting.reply().expect(200)["reply"], "seven");
    assert_eq!(client.post(&path, &text("eight")).code(), "no_call");
}

fn a_machine_that_hears_nobody_says_to_ask_again() {
    let mut town = Town::on(Machines::start(3));
    let mut client = town.client();
    let boundary = r#"{"name": "support"}"#;
    town.machines.kill(2);
    town.machines.kill(3);
    let unsure = client.post("/v1/boundaries", boundary);
    assert_eq!((unsure.status, &*unsure.code()), (503, "ask_again"));
    assert_eq!(unsure.header("retry-after"), Some("1"));
    let id = unsure.header("idempotency-key").unwrap();
    let header = format!("Idempotency-Key: {id}");
    town.machines.begin(2);
    // Whether it was made then or is now, it is made once.
    wait_until(|| {
        let reply = client.ask("POST", "/v1/boundaries", &[&header], boundary);
        assert!(matches!(reply.status, 200 | 503), "{}", reply.body);
        reply.status == 200
    });
}

/// The number of the process that is no more.
fn kill_door(town: &Town) -> Pid {
    let door = town.machines.child(1, Child::Door).unwrap();
    assert!(town.machines.kill_child(1, Child::Door));
    door
}

fn a_door_that_dies_takes_nobodys_work_with_it() {
    let town = town_with_anna();
    let mut client = town.client();
    let id = id(&client.post(ANNA, &text("sleep")).expect(202));
    client.send("GET", &format!("/v1/requests/{id}?wait=30"), &[], "");
    let door = kill_door(&town);
    assert_eq!(client.rest().unwrap(), "");
    // The system takes connections meanwhile, and the next door answers them.
    let mut client = town.client();
    let request = client.get(&format!("/v1/requests/{id}"));
    assert_eq!(request.expect(200)["state"], "waiting");
    assert_ne!(town.machines.child(1, Child::Door), Some(door));
}

/// Sends messages to an agent of its own one after the other, each until its reply is there.
fn talk((address, key): (SocketAddr, &str), sender: usize, replies: &AtomicUsize) {
    for index in 0..MESSAGES {
        let number = u64::try_from(sender * MESSAGES + index).unwrap();
        let name = RequestName::new(now(), number);
        let body = json!({"text": format!("number {index}"), "program": "assistant"}).to_string();
        let request = format!(
            "POST /v1/agents/a{sender}/messages?wait=30 HTTP/1.1\r\nHost: x\r\n\
             Authorization: Bearer {key}\r\nIdempotency-Key: {name}\r\nConnection: close\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let reply = format!("you said: number {index}");
        wait_until(|| answer(address, request.as_bytes()).contains(&reply));
        replies.fetch_add(1, Ordering::Relaxed);
    }
}

const SENDERS: usize = 16;
/// As many turns as are shown.
const MESSAGES: usize = 20;

fn doors_that_die_under_load_lose_and_repeat_no_message() {
    let town = town_with_anna();
    let replies = AtomicUsize::new(0);
    thread::scope(|scope| {
        for sender in 0..SENDERS {
            let (someone, replies) = ((town.address, &*town.key), &replies);
            scope.spawn(move || talk(someone, sender, replies));
        }
        for deaths in 1..4 {
            wait_until(|| replies.load(Ordering::Relaxed) >= 80 * deaths - 40);
            let door = kill_door(&town);
            let next = || town.machines.child(1, Child::Door);
            wait_until(|| next().is_some_and(|other| other != door));
        }
    });
    for sender in 0..SENDERS {
        let path = format!("/v1/agents/a{sender}/turns");
        let page = town.client().get(&path).expect(200);
        let turns = page["items"].as_array().unwrap().iter();
        let mut said: Vec<_> = turns.map(|turn| turn["reply"].clone()).collect();
        said.reverse();
        let right = (0..MESSAGES).map(|index| json!(format!("you said: number {index}")));
        assert_eq!(said, right.collect::<Vec<_>>());
    }
}
