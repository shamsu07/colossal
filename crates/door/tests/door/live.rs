//! What people hear while an agent works.

use std::collections::BTreeSet;

use colossal_core::Attempt;
use serde_json::{Value, json};

use crate::client::Client;
use crate::town::Town;

const EVENTS: &str = "Accept: text/event-stream";

/// Someone who watches the reply to a message that asks the model.
fn think(town: &Town, client: &mut Client) -> (String, Attempt) {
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
        town.world.next_call(),
    )
}

pub(crate) fn delta(text: &str) -> Vec<u8> {
    let delta = json!({"type": "content_block_delta", "delta": {"text": text}});
    format!("event: content_block_delta\ndata: {delta}\n\n").into_bytes()
}

/// The next event, which has to have this name.
fn expect(client: &mut Client, name: &str) -> Value {
    let event = client.event().unwrap();
    assert_eq!(event.0, name, "{}", event.1);
    event.1
}

#[test]
fn someone_who_watches_hears_the_model_and_then_the_whole_reply() {
    let town = Town::new();
    town.furnish();
    let mut client = town.client();
    let (id, attempt) = think(&town, &mut client);
    let mut at = 0;
    for text in ["Grö", "ße"] {
        let piece = delta(text);
        let length = piece.len() as u64;
        town.post.piece(attempt, at, piece);
        at += length;
        let heard = expect(&mut client, "text");
        assert_eq!(
            heard,
            json!({"call": "1.1.0", "tool": "claude", "text": text})
        );
    }
    town.world.answer(attempt, "Größe");
    let right = json!({"id": id, "state": "answered", "reply": "Größe"});
    assert_eq!(expect(&mut client, "request"), right);
    assert_eq!(client.event(), None);
    // The connection is still good.
    client.get("/v1/agents/anna").expect(200);
}

#[test]
fn someone_who_watches_hears_that_a_call_is_made_again() {
    let town = Town::new();
    town.furnish();
    let mut client = town.client();
    let (_, first) = think(&town, &mut client);
    town.post.piece(first, 0, delta("on"));
    expect(&mut client, "text");
    town.world.lose(first);
    let second = town.world.next_call();
    assert_eq!((second.call, second.number), (first.call, 2));
    town.post.piece(second, 0, delta("one"));
    assert_eq!(
        expect(&mut client, "again"),
        json!({"call": "1.1.0", "tool": "claude"})
    );
    assert_eq!(expect(&mut client, "text")["text"], "one");
    // Something got lost on the way.
    town.post.piece(second, 1_000, delta("three"));
    expect(&mut client, "missed");
}

#[test]
fn only_the_turn_that_took_the_message_in_is_heard() {
    let town = Town::new();
    town.furnish();
    let mut first = town.client();
    let (_, attempt) = think(&town, &mut first);
    let mut second = town.client();
    let body = json!({"text": "hello"}).to_string();
    second.send("POST", "/v1/agents/anna/messages", &[EVENTS], &body);
    second.head();
    expect(&mut second, "request");
    town.post.piece(attempt, 0, delta("for the first"));
    expect(&mut first, "text");
    town.world.answer(attempt, "done");
    assert_eq!(expect(&mut second, "request")["reply"], "you said: hello");
}

#[test]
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
    let (_, attempt) = think(&town, &mut other);
    town.post.piece(attempt, 0, delta("hm"));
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

#[test]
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

#[test]
fn whoever_lost_their_key_hears_no_more_words() {
    let town = Town::new();
    town.furnish();
    let eve = town.person("", "eve", &["read", "write"]);
    let mut client = Client::new(town.address, &eve);
    let (_, attempt) = think(&town, &mut client);
    let number = eve.split('_').nth(2).unwrap();
    town.client()
        .delete(&format!("/v1/people/{number}"))
        .expect(200);
    let mut other = town.client();
    other.send("GET", "/v1/agents/anna/events", &[], "");
    other.head();
    expect(&mut other, "agent");
    town.post.piece(attempt, 0, delta("a secret"));
    // Once another has heard it, eve would have too.
    expect(&mut other, "text");
    town.world.answer(attempt, "a secret");
    let error = expect(&mut client, "error");
    assert_eq!(error["error"]["code"], "denied", "{error}");
}
