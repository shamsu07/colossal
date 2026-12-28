//! Calls that wait for a person: to agree to them, or to find out whether they happened.

use serde_json::{Value, json};

use super::town::Town;
use crate::Test;
use crate::client::{Client, wait_until};

pub(crate) const TESTS: &[Test] = tests![
    a_person_sees_the_exact_request_before_it_goes_out,
    a_call_that_a_person_refuses_never_goes_out,
    a_lost_call_is_settled_by_what_a_person_found_out,
    whatever_needs_a_person_is_found_at_all_depths,
];

const MESSAGES: &str = "/v1/agents/anna/messages";

/// A town whose agent has begun a call to a tool with these terms.
fn town_with_call(more: &Value) -> Town {
    let town = Town::new();
    let mut client = town.client();
    town.put_program();
    let mut tool = json!({"address": town.providers.bookings(), "price": {"each": "0.0125"}});
    tool.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    client
        .put("/v1/tools/bookings", &tool.to_string())
        .expect(200);
    let book = r#"{"text": "book", "program": "assistant"}"#;
    client.post(MESSAGES, book).expect(202);
    town
}

/// The one thing that needs a person, once it is there.
fn needs(client: &mut Client) -> Value {
    let mut item = Value::Null;
    wait_until(|| {
        let mut stuck = client.get("/v1/stuck").expect(200);
        item = stuck["items"]
            .get_mut(0)
            .map(Value::take)
            .unwrap_or_default();
        item.is_object()
    });
    item
}

fn reply(client: &mut Client) -> Value {
    let turns = client.get("/v1/agents/anna/turns").expect(200);
    turns["items"][0]["reply"].clone()
}

fn a_person_sees_the_exact_request_before_it_goes_out() {
    let town = town_with_call(&json!({"ask_first": true}));
    let mut client = town.client();
    let item = needs(&mut client);
    let hash = item["request"].as_str().unwrap().to_owned();
    let call = item["call"].as_str().unwrap().to_owned();
    let until = item["until"].clone();
    let right = json!({
        "agent": "anna", "needs": "decide", "call": call, "tool": "bookings", "method": "POST",
        "address": format!("{}book", town.providers.bookings()),
        "headers": [
            ["content-type", "application/json"], ["accept", "*/*"], ["user-agent", "node"],
        ],
        "body": "{\"table\": 4}",
        "most": "0.0125", "until": until, "request": hash,
    });
    assert_eq!(item, right);
    let by_name = format!("/v1/calls/{call}");
    assert_eq!(client.get(&by_name).expect(200), right);
    // This one is still to be made.
    let (name, attempt) = call.rsplit_once('-').unwrap();
    let next = attempt.parse::<u32>().unwrap() + 1;
    let next = client.get(&format!("/v1/calls/{name}-{next}"));
    assert_eq!(next.code(), "no_call");
    client
        .post("/v1/boundaries", r#"{"name": "room"}"#)
        .expect(200);
    let stranger = town.person("room", "eve", &["read"]);
    let mut stranger = Client::new(town.address, &stranger);
    assert_eq!(stranger.get(&by_name).code(), "no_call");
    let why = client.get("/v1/agents/anna/why").expect(200);
    assert_eq!(why["waits"][0]["stage"], "asking", "{why}");
    assert_eq!(why["spent"]["set_aside"], "0.00", "{why}");

    let agree = format!("/v1/calls/{call}/agree");
    let other = json!({"request": "0".repeat(64)}).to_string();
    assert_eq!(client.post(&agree, &other).code(), "other_request");
    let this = json!({"request": hash, "seconds": 60}).to_string();
    client.post(&agree, &this).expect(200);
    let answer = town.providers.next_call();
    assert_eq!(client.get(&by_name).code(), "no_call");
    // One yes is for one call.
    assert_eq!(client.post(&agree, &this).code(), "wrong_state");
    answer.answer("booked");
    wait_until(|| reply(&mut client) == "booked");
}

fn a_call_that_a_person_refuses_never_goes_out() {
    let town = town_with_call(&json!({"ask_first": true}));
    let mut client = town.client();
    let item = needs(&mut client);
    let path = format!("/v1/calls/{}/refuse", item["call"].as_str().unwrap());
    let body = json!({"request": item["request"]}).to_string();
    // Those who may write to the agent can't decide about it.
    let writer = town.person("", "eve", &["read", "write"]);
    let mut writer = Client::new(town.address, &writer);
    assert_eq!(writer.post(&path, &body).code(), "denied");
    client.post(&path, &body).expect(200);
    wait_until(|| reply(&mut client) == "it ended: refused");
    assert_eq!(client.get("/v1/stuck").expect(200)["items"], json!([]));
    assert_eq!(client.post(&path, &body).code(), "no_call");
}

fn a_lost_call_is_settled_by_what_a_person_found_out() {
    for (finding, right) in [
        (
            json!({"happened": true, "answer": "table 4", "cost": "0.0125"}),
            "table 4",
        ),
        (json!({"happened": false, "cost": "0"}), "it ended: failed"),
    ] {
        let town = town_with_call(&json!({"sending": "once"}));
        let mut client = town.client();
        drop(town.providers.next_call());
        let item = needs(&mut client);
        assert_eq!(item["needs"], "settle", "{item}");
        let path = format!("/v1/calls/{}", item["call"].as_str().unwrap());
        let wrong = json!({"happened": false, "answer": "x", "cost": "0"}).to_string();
        assert_eq!(client.post(&path, &wrong).code(), "bad_request");
        assert_eq!(client.get(&path).expect(200), item);
        client.post(&path, &finding.to_string()).expect(200);
        wait_until(|| reply(&mut client) == right);
        let agent = client.get("/v1/agents/anna").expect(200);
        assert_eq!(agent["spent"]["set_aside"], "0.00", "{agent}");
        assert_eq!(client.post(&path, &finding.to_string()).code(), "no_call");
    }
}

fn whatever_needs_a_person_is_found_at_all_depths() {
    let town = Town::new();
    town.furnish();
    let mut client = town.client();
    let mut right = Vec::new();
    let mut place = String::new();
    for depth in 0..5 {
        for index in 0..3 {
            let body = r#"{"text": "ask well?", "program": "assistant"}"#;
            let path = format!("/v1/agents/a{index}/messages?in={place}");
            client.post(&path, body).expect(202);
            right.push((place.clone(), format!("a{index}")));
        }
        let boundary = json!({"name": format!("d{depth}")}).to_string();
        client
            .post(&format!("/v1/boundaries?in={place}"), &boundary)
            .expect(200);
        let slash = if place.is_empty() { "" } else { "/" };
        place = format!("{place}{slash}d{depth}");
    }
    right.sort();
    let mut found = Vec::new();
    wait_until(|| {
        found.clear();
        let mut after = String::new();
        loop {
            let page = client.get(&format!("/v1/stuck?limit=2{after}")).expect(200);
            for item in page["items"].as_array().unwrap() {
                let text = |name: &str| item[name].as_str().unwrap_or_default().to_owned();
                found.push((text("in"), text("agent")));
            }
            match page["next"].as_str() {
                Some(next) => after = format!("&after={next}"),
                None => break,
            }
        }
        found.len() >= right.len()
    });
    found.sort();
    assert_eq!(found, right);
}
