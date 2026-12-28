//! What people hear while an agent works.

use std::collections::BTreeSet;
use std::thread;
use std::time::{Duration, Instant};

use colossal_door::RequestName;
use serde_json::{Value, json};

use super::providers::Call;
use super::town::Town;
use crate::Test;
use crate::client::Client;
use crate::machines::{Machines, PATIENCE};
use crate::people::now;

pub(crate) const TESTS: &[Test] = tests![
    someone_who_watches_hears_the_model_and_then_the_whole_reply,
    someone_who_watches_hears_that_a_call_is_made_again,
    whoever_comes_back_to_the_same_attempt_hears_that_words_are_missing,
    whoever_comes_back_to_another_attempt_sees_it_by_its_number,
    people_at_any_machine_hear_the_model,
    only_the_turn_that_took_the_message_in_is_heard,
    someone_who_watches_an_agent_hears_all_its_turns_and_changes,
    an_agent_has_only_so_many_who_watch_it,
    words_are_for_those_who_may_read,
    whoever_lost_their_key_hears_no_more_words,
];

const EVENTS: &str = "Accept: text/event-stream";

/// Someone who watches the reply to a message that asks the model.
fn think(town: &Town, client: &mut Client) -> (String, Call) {
    let body = json!({"text": "think", "program": "assistant"}).to_string();
    client.send("POST", "/v1/agents/anna/messages", &[EVENTS], &body);
    let head = client.head();
    assert_eq!(
        (head.status, head.header("content-type")),
        (200, Some("text/event-stream"))
    );
    let (name, first) = client.event().unwrap();
    assert_eq!((&*name, &first["state"]), ("request", &json!("waiting")));
    (
        first["id"].as_str().unwrap().to_owned(),
        town.providers.next_call(),
    )
}

/// The same reader once their connection broke.
fn come_back(town: &Town, id: &str) -> Client {
    let mut client = town.client();
    let id = format!("Idempotency-Key: {id}");
    let body = json!({"text": "think", "program": "assistant"}).to_string();
    client.send("POST", "/v1/agents/anna/messages", &[EVENTS, &id], &body);
    client.head();
    assert_eq!(expect(&mut client, "request")["state"], "waiting");
    client
}

/// The next event, which has to have this name.
fn expect(client: &mut Client, name: &str) -> Value {
    let event = client.event().unwrap();
    assert_eq!(event.0, name, "{}", event.1);
    event.1
}

fn someone_who_watches_hears_the_model_and_then_the_whole_reply() {
    let town = Town::new();
    town.furnish();
    let mut client = town.client();
    let (id, mut call) = think(&town, &mut client);
    for text in ["Grö", "ße"] {
        call.say(text);
        let heard = expect(&mut client, "text");
        assert_eq!(
            heard,
            json!({"call": "1.1.0", "attempt": 1, "tool": "claude", "text": text})
        );
    }
    call.answer("Größe");
    let right = json!({"id": id, "state": "answered", "reply": "Größe"});
    assert_eq!(expect(&mut client, "request"), right);
    assert_eq!(client.event(), None);
    // The connection is still good.
    client.get("/v1/agents/anna").expect(200);
}

fn someone_who_watches_hears_that_a_call_is_made_again() {
    let town = Town::new();
    town.furnish();
    let mut client = town.client();
    let (_, mut first) = think(&town, &mut client);
    first.say("on");
    expect(&mut client, "text");
    drop(first);
    let mut second = town.providers.next_call();
    second.say("one");
    assert_eq!(
        expect(&mut client, "again"),
        json!({"call": "1.1.0", "attempt": 2, "tool": "claude"})
    );
    assert_eq!(expect(&mut client, "text")["text"], "one");
}

fn whoever_comes_back_to_the_same_attempt_hears_that_words_are_missing() {
    let town = Town::new();
    town.furnish();
    let mut client = town.client();
    let (id, mut call) = think(&town, &mut client);
    call.say("one");
    assert_eq!(expect(&mut client, "text")["attempt"], 1);
    drop(client);
    call.say("two");
    let mut client = come_back(&town, &id);
    call.say("three");
    expect(&mut client, "missed");
    let mut heard = expect(&mut client, "text");
    // It may have come back in time for this.
    if heard["text"] == "two" {
        heard = expect(&mut client, "text");
    }
    assert_eq!(
        (&heard["text"], &heard["attempt"]),
        (&json!("three"), &json!(1))
    );
}

fn whoever_comes_back_to_another_attempt_sees_it_by_its_number() {
    let town = Town::new();
    town.furnish();
    let mut client = town.client();
    let (id, mut first) = think(&town, &mut client);
    first.say("on");
    expect(&mut client, "text");
    drop(client);
    drop(first);
    let mut second = town.providers.next_call();
    let mut client = come_back(&town, &id);
    second.say("one");
    let right = json!({"call": "1.1.0", "attempt": 2, "tool": "claude", "text": "one"});
    assert_eq!(expect(&mut client, "text"), right);
}

/// One machine makes the call, and here is someone at each.
fn people_at_any_machine_hear_the_model() {
    let town = Town::on(Machines::start(3));
    town.furnish();
    let id = format!("Idempotency-Key: {}", RequestName::new(now(), 1));
    let body = json!({"text": "think", "program": "assistant"}).to_string();
    let clients = (1..=3).map(|machine| {
        let mut client = Client::new(town.machines.door(machine), &town.key);
        client.send("POST", "/v1/agents/anna/messages", &[EVENTS, &id], &body);
        client.head();
        assert_eq!(expect(&mut client, "request")["state"], "waiting");
        client
    });
    let clients: Vec<_> = clients.collect();
    let mut call = town.providers.next_call();
    let speaker = thread::spawn(move || {
        for _ in 0..10 {
            call.say("hm");
            thread::sleep(Duration::from_millis(50));
        }
        // For longer than a machine believes that people at another one listen.
        thread::sleep(Duration::from_secs(4));
        call.say("last");
        // The words and the reply don't come the same way.
        thread::sleep(Duration::from_secs(2));
        call.answer("done");
    });
    for (place, mut client) in clients.into_iter().enumerate() {
        let mut words = String::new();
        loop {
            let (name, data) = client.event().unwrap();
            match &*name {
                "text" => words += data["text"].as_str().unwrap(),
                // The first ones, before all machines knew that someone listens.
                "missed" => assert_eq!(words, ""),
                _ => break assert_eq!(data["reply"], "done"),
            }
        }
        assert!(words.ends_with("last"), "machine {}: {words}", place + 1);
    }
    speaker.join().unwrap();
}

fn only_the_turn_that_took_the_message_in_is_heard() {
    let town = Town::new();
    town.furnish();
    let mut first = town.client();
    let (_, mut call) = think(&town, &mut first);
    let mut second = town.client();
    let body = json!({"text": "hello"}).to_string();
    second.send("POST", "/v1/agents/anna/messages", &[EVENTS], &body);
    second.head();
    expect(&mut second, "request");
    call.say("for the first");
    expect(&mut first, "text");
    call.answer("done");
    assert_eq!(expect(&mut second, "request")["reply"], "you said: hello");
}

fn someone_who_watches_an_agent_hears_all_its_turns_and_changes() {
    let town = Town::new();
    town.furnish();
    let mut client = town.client();
    let make = json!({"name": "anna", "program": "assistant", "text": "hello"}).to_string();
    client.post("/v1/agents?wait=30", &make).expect(200);
    let mut watcher = town.client();
    watcher.send("GET", "/v1/agents/anna/events", &[], "");
    watcher.head();
    assert_eq!(expect(&mut watcher, "agent")["state"], "idle");
    let mut other = town.client();
    let (_, mut call) = think(&town, &mut other);
    call.say("hm");
    let mut heard = BTreeSet::new();
    while heard.len() < 2 {
        let (name, event) = watcher.event().unwrap();
        match &*name {
            "text" => assert_eq!(event["text"], "hm"),
            _ => assert_eq!((&*name, &event["state"]), ("agent", &json!("waiting"))),
        }
        heard.insert(name);
    }
    client.delete("/v1/agents/anna").expect(200);
    let last = std::iter::from_fn(|| watcher.event()).last().unwrap();
    assert_eq!((&*last.0, &last.1["state"]), ("agent", &json!("ended")));
}

fn an_agent_has_only_so_many_who_watch_it() {
    let town = Town::new();
    town.furnish();
    let make = json!({"name": "anna", "program": "assistant", "text": "hello"}).to_string();
    let made = town.client().post("/v1/agents?wait=30", &make);
    made.expect(200);
    let watch = || {
        let mut client = town.client();
        client.send("GET", "/v1/agents/anna/events", &[], "");
        (client.head().status, client)
    };
    let (_, mut first) = watch();
    let others: Vec<_> = (0..99).map(|_| watch()).collect();
    assert!(others.iter().all(|(status, _)| *status == 200));
    assert_eq!(watch().0, 429);
    // Those who are there hear everything all the same.
    expect(&mut first, "agent");
    let mut writer = town.client();
    let (_, mut call) = think(&town, &mut writer);
    call.say("hm");
    while first.event().unwrap().0 != "text" {}
    drop(first);
    let start = Instant::now();
    while watch().0 != 200 {
        assert!(start.elapsed() < PATIENCE, "nobody noticed that one left");
        thread::sleep(Duration::from_millis(10));
    }
}

fn words_are_for_those_who_may_read() {
    let town = Town::new();
    town.furnish();
    let key = town.person("", "writer", &["write"]);
    let mut writer = Client::new(town.address, &key);
    let body = json!({"text": "hello", "program": "assistant"}).to_string();
    let path = "/v1/agents/anna/messages";
    let refused = writer.ask("POST", path, &[EVENTS], &body);
    assert_eq!((refused.status, &*refused.code()), (403, "denied"));
    writer.post(&format!("{path}?wait=30"), &body).expect(200);
}

fn whoever_lost_their_key_hears_no_more_words() {
    let town = Town::new();
    town.furnish();
    let eve = town.person("", "eve", &["read", "write"]);
    let mut client = Client::new(town.address, &eve);
    let (_, mut call) = think(&town, &mut client);
    let number = eve.split('_').nth(2).unwrap();
    town.client()
        .delete(&format!("/v1/people/{number}"))
        .expect(200);
    let mut other = town.client();
    other.send("GET", "/v1/agents/anna/events", &[], "");
    other.head();
    expect(&mut other, "agent");
    call.say("a secret");
    // Once another has heard it, eve would have too.
    expect(&mut other, "text");
    call.answer("a secret");
    let error = expect(&mut client, "error");
    assert_eq!(error["error"]["code"], "denied", "{error}");
}
