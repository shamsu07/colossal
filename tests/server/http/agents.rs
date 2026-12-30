//! Agents seen from outside: in pages, inside each other, and changed only on trial.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::town::Town;
use crate::Test;
use crate::client::{Client, wait_until};
use crate::machines::ENGINE;

pub(crate) const TESTS: &[Test] = tests![
    pages_have_everything_once,
    helpers_of_an_agent_have_addresses,
    a_dry_run_says_what_would_happen_and_changes_nothing,
    whoever_watches_an_agent_hears_each_change,
    whoever_loses_the_right_to_watch_hears_no_more,
    people_hear_of_a_program_that_a_new_release_does_not_load,
];

fn town() -> Town {
    let town = Town::new();
    town.furnish();
    town
}

fn say(client: &mut Client, path: &str, text: &str) -> Value {
    let body = json!({"text": text, "program": "assistant"}).to_string();
    let reply = client.post(&format!("{path}/messages?wait=30"), &body);
    reply.expect(200)
}

/// All items of a list, page by page, with the number of pages.
fn pages(client: &mut Client, path: &str, limit: usize) -> (Vec<Value>, usize) {
    let (mut items, mut after, mut count) = (Vec::new(), String::new(), 0);
    loop {
        let mark = if path.contains('?') { '&' } else { '?' };
        let page = client.get(&format!("{path}{mark}limit={limit}{after}"));
        let page = page.expect(200);
        let new = page["items"].as_array().unwrap();
        assert!(new.len() <= limit, "{page}");
        items.extend(new.iter().cloned());
        count += 1;
        assert!(count < 1_000, "it has no end");
        match page["next"].as_str() {
            Some(next) => after = format!("&after={next}"),
            None => return (items, count),
        }
    }
}

fn names(items: &[Value], field: &str) -> BTreeSet<String> {
    let names = items.iter().map(|item| item[field].as_str().unwrap());
    let set: BTreeSet<String> = names.map(str::to_owned).collect();
    assert_eq!(set.len(), items.len(), "nothing is there twice");
    set
}

fn pages_have_everything_once() {
    let town = town();
    let mut client = town.client();
    let mut right = BTreeSet::new();
    for index in 0..23 {
        // Names that take care in an address.
        let name = format!("agent/{index} @ñ");
        say(
            &mut client,
            &format!("/v1/agents/agent%2F{index}%20@%C3%B1"),
            "hello",
        );
        right.insert(name);
        client
            .put(&format!("/v1/programs/program%2F{index}"), "let it run")
            .expect(200);
        let boundary = json!({"name": format!("b{index}")}).to_string();
        client.post("/v1/boundaries", &boundary).expect(200);
    }
    for limit in [1, 7, 23, 100] {
        let (agents, _) = pages(&mut client, "/v1/agents", limit);
        assert_eq!(names(&agents, "name"), right, "{limit}");
        let (programs, _) = pages(&mut client, "/v1/programs", limit);
        assert_eq!(names(&programs, "name").len(), 24, "{limit}");
        let (boundaries, count) = pages(&mut client, "/v1/boundaries", limit);
        assert_eq!(names(&boundaries, "name").len(), 23, "{limit}");
        assert!(count <= 23 / limit + 2, "{count} pages of {limit}");
    }
    let other = client.get("/v1/agents?limit=1").expect(200);
    let next = other["next"].as_str().unwrap();
    // The end of a page of one list means nothing in another.
    let wrong = client.get(&format!("/v1/people?after={next}"));
    assert_eq!(wrong.code(), "bad_request");
}

fn helpers_of_an_agent_have_addresses() {
    let town = town();
    let mut client = town.client();
    let anna = "/v1/agents/anna";
    assert_eq!(say(&mut client, anna, "make ben")["reply"], "made");
    let (inside, _) = pages(&mut client, "/v1/agents?in=@anna", 100);
    assert_eq!(names(&inside, "name"), BTreeSet::from(["ben".to_owned()]));
    client.get("/v1/agents/ben?in=@anna").expect(200);
    assert_eq!(client.get("/v1/agents/ben").code(), "no_agent");
    assert_eq!(client.get(anna).expect(200)["agents"], 1);
    client.delete(anna).expect(200);
    assert_eq!(client.get("/v1/agents/ben?in=@anna").code(), "no_agent");
}

fn a_dry_run_says_what_would_happen_and_changes_nothing() {
    let town = town();
    let mut client = town.client();
    say(&mut client, "/v1/agents/anna", "hello");
    let before = client.get("/v1/agents/anna").expect(200);
    for (method, path, body) in [
        ("DELETE", "/v1/agents/anna", ""),
        ("POST", "/v1/agents/anna/hold", ""),
        ("POST", "/v1/agents/anna/messages", r#"{"text": "x"}"#),
        ("PUT", "/v1/agents/anna/limits", r#"{"day": "1"}"#),
        ("POST", "/v1/boundaries", r#"{"name": "new"}"#),
        ("PUT", "/v1/programs/new", "let it run"),
        (
            "PUT",
            "/v1/tool-keys/new",
            r#"{"key": "a-key-of-a-provider"}"#,
        ),
        (
            "POST",
            "/v1/people",
            r#"{"name": "eve", "rights": ["read"]}"#,
        ),
    ] {
        let tried = client.ask(method, &format!("{path}?dry-run"), &[], body);
        let tried = tried.expect(200);
        assert_eq!(tried["dry_run"], true, "{method} {path}: {tried}");
        assert!(tried.get("key").is_none(), "{tried}");
    }
    assert_eq!(client.get("/v1/agents/anna").expect(200), before);
    for path in ["/v1/boundaries", "/v1/programs", "/v1/people"] {
        let list = client.get(path).expect(200).to_string();
        assert!(!list.contains("new") && !list.contains("eve"), "{list}");
    }
    // It refuses what the change itself would be refused for.
    let resume = client.post("/v1/agents/anna/resume?dry-run", "");
    assert_eq!(resume.code(), "not_held");
    let broken = client.put("/v1/programs/new?dry-run", "! it throws");
    assert_eq!(broken.code(), "bad_program");
}

fn whoever_watches_an_agent_hears_each_change() {
    let town = town();
    let mut client = town.client();
    say(&mut client, "/v1/agents/anna", "hello");
    let mut watcher = town.client();
    watcher.send("GET", "/v1/agents/anna/events", &[], "");
    assert_eq!(
        watcher.head().header("content-type"),
        Some("text/event-stream")
    );
    let state = |watcher: &mut Client, right: &str| {
        loop {
            let (name, agent) = watcher.event().unwrap();
            assert_eq!(name, "agent");
            if agent["state"] == right {
                return;
            }
        }
    };
    state(&mut watcher, "idle");
    client.post("/v1/agents/anna/hold", "").expect(200);
    state(&mut watcher, "held");
    client.post("/v1/agents/anna/resume", "").expect(200);
    state(&mut watcher, "idle");
}

fn whoever_loses_the_right_to_watch_hears_no_more() {
    let town = town();
    let mut client = town.client();
    say(&mut client, "/v1/agents/anna", "hello");
    let key = town.person("", "eve", &["read"]);
    let mut eve = Client::new(town.address, &key);
    eve.send("GET", "/v1/agents/anna/events", &[], "");
    eve.head();
    assert_eq!(eve.event().unwrap().0, "agent");
    let number = key.split('_').nth(2).unwrap();
    client.delete(&format!("/v1/people/{number}")).expect(200);
    let (name, data) = eve.event().unwrap();
    assert_eq!(
        (&*name, &data["error"]["code"]),
        ("error", &json!("denied"))
    );
    assert_eq!(eve.event(), None);
}

fn people_hear_of_a_program_that_a_new_release_does_not_load() {
    let mut town = town();
    let old = r#" {"status":"done","result":"hello","effects":[]}"#;
    let mut client = town.client();
    client.put("/v1/programs/old", old).expect(200);
    let message = r#"{"text": "hello", "program": "old"}"#;
    let messages = "/v1/agents/anna/messages";
    client
        .post(&format!("{messages}?wait=30"), message)
        .expect(200);

    // The next one refuses a program that begins with a space.
    let engine = ENGINE.replace("(i32.const 33)", "(i32.const 32)");
    assert_ne!(engine, ENGINE);
    let module = wat::parse_str(engine).unwrap();
    town.machines.install(&module, "an adapter");
    town.machines.kill(1);
    town.machines.begin(1);
    let mut client = town.client();
    // It leads only after a moment, and has people ask again until then.
    wait_until(|| client.post(messages, message).status == 202);
    let mut stuck = Value::Null;
    wait_until(|| {
        stuck = client.get("/v1/stuck").expect(200)["items"][0].clone();
        stuck.is_object()
    });
    let right = json!({"agent": "anna", "needs": "resume", "held": "not_loaded"});
    assert_eq!(stuck, right);
    let why = client.get("/v1/agents/anna/why").expect(200);
    let because = why["because"][0].as_str().unwrap();
    assert!(because.contains("doesn't load"), "{why}");

    let program = r#"{"program": "assistant"}"#;
    client.put("/v1/agents/anna/program", program).expect(200);
    client.post("/v1/agents/anna/resume", "").expect(200);
    wait_until(|| {
        let turns = client.get("/v1/agents/anna/turns").expect(200);
        turns["items"][0]["reply"] == "you said: hello"
    });
}
