//! Who may do what, and what those hear who may not.

use serde_json::{Value, json};

use super::script;
use super::town::Town;
use crate::Test;
use crate::agents::COUNTS;
use crate::client::{Client, wait_until};

pub(crate) const TESTS: &[Test] = tests![
    everything_takes_its_own_right_and_no_other,
    every_bad_key_hears_the_same,
    nobody_reaches_out_of_their_own_boundary,
    a_private_inside_looks_the_same_whatever_is_there,
    what_waits_elsewhere_looks_the_same_as_what_is_nowhere,
    a_private_boundary_can_be_shown_and_hidden_again,
    whoever_drew_their_own_secret_is_the_only_one_who_has_the_key,
    a_new_key_is_shown_once,
];

pub(crate) const RIGHTS: [&str; 5] = ["read", "write", "operate", "build", "rule"];

/// One request for each right that something needs, with a body that can be read.
const NEEDS: [(&str, &str, &str, &str); 43] = [
    ("read", "GET", "/v1/agents", ""),
    ("read", "GET", "/v1/agents/anna", ""),
    ("read", "GET", "/v1/agents/anna/why", ""),
    ("read", "GET", "/v1/agents/anna/turns", ""),
    ("read", "GET", "/v1/agents/anna/values", ""),
    ("read", "GET", "/v1/agents/anna/lists", ""),
    ("read", "GET", "/v1/programs", ""),
    ("read", "GET", "/v1/tools", ""),
    ("read", "GET", "/v1/boundaries", ""),
    ("read", "GET", "/v1/boundary", ""),
    ("read", "GET", "/v1/boundary/doors", ""),
    ("read", "GET", "/v1/people", ""),
    ("read", "GET", "/v1/stuck", ""),
    ("read", "GET", "/v1/questions/0-0-0-0-0-0", ""),
    ("read", "GET", "/v1/calls/0-0-0-0-0-0", ""),
    ("read", "GET", "/v1/cluster", ""),
    ("read", "GET", "/metrics", ""),
    (
        "write",
        "POST",
        "/v1/agents/anna/messages",
        r#"{"text": "x"}"#,
    ),
    (
        "write",
        "POST",
        "/v1/questions/0-0-0-0-0-0",
        r#"{"text": "x"}"#,
    ),
    ("operate", "POST", "/v1/agents/anna/hold", ""),
    ("operate", "POST", "/v1/agents/anna/resume", ""),
    (
        "operate",
        "POST",
        "/v1/agents/anna/end-turn",
        r#"{"turn": 9}"#,
    ),
    ("operate", "POST", "/v1/boundary/pause?in=support", ""),
    ("operate", "POST", "/v1/boundary/resume?in=support", ""),
    (
        "operate",
        "POST",
        "/v1/calls/0-0-0-0-0-0",
        r#"{"happened": false, "cost": "0"}"#,
    ),
    ("build", "PUT", "/v1/programs/other", "let it run"),
    ("build", "DELETE", "/v1/programs/nothing", ""),
    (
        "build",
        "PUT",
        "/v1/agents/anna/program",
        r#"{"program": "assistant"}"#,
    ),
    ("build", "POST", "/v1/boundaries", r#"{"name": "new"}"#),
    ("build", "DELETE", "/v1/agents/nobody", ""),
    ("rule", "PUT", "/v1/agents/anna/limits", "{}"),
    ("rule", "PUT", "/v1/boundary/limits?in=support", "{}"),
    ("rule", "DELETE", "/v1/tools/nothing", ""),
    (
        "rule",
        "PUT",
        "/v1/tool-keys/crm",
        r#"{"key": "a-key-of-a-provider"}"#,
    ),
    (
        "rule",
        "POST",
        "/v1/boundary/doors/open",
        r#"{"door": "among"}"#,
    ),
    (
        "operate",
        "POST",
        "/v1/calls/0-0-0-0-0-0/agree",
        r#"{"request": "0000000000000000000000000000000000000000000000000000000000000000"}"#,
    ),
    (
        "rule",
        "POST",
        "/v1/boundary/hand?in=support",
        r#"{"tool": "claude"}"#,
    ),
    (
        "rule",
        "POST",
        "/v1/boundary/take-back?in=support",
        r#"{"tool": "claude"}"#,
    ),
    (
        "rule",
        "POST",
        "/v1/boundary/own-tools/allow?in=support",
        "",
    ),
    (
        "rule",
        "POST",
        "/v1/tools/claude/accept",
        r#"{"owner": 0, "address": "https://a.example/"}"#,
    ),
    (
        "build",
        "POST",
        "/v1/programs/assistant/take",
        r#"{"version": 1}"#,
    ),
    ("read", "GET", "/v1/programs/assistant/offered", ""),
    ("rule", "DELETE", "/v1/people/999", ""),
];

fn town() -> Town {
    let town = Town::new();
    town.furnish();
    let mut client = town.client();
    let hello = r#"{"text": "hello", "program": "assistant"}"#;
    client
        .post("/v1/agents/anna/messages?wait=30", hello)
        .expect(200);
    boundary(&mut client, "support");
    town
}

fn boundary(client: &mut Client, name: &str) {
    let body = json!({"name": name}).to_string();
    client.post("/v1/boundaries", &body).expect(200);
}

/// Adds two people who have every right in a place, and puts it in their hands.
pub(crate) fn entrust(town: &Town, place: &str) -> Vec<Client> {
    let keys = ["clara", "dan"].map(|name| town.person(place, name, &RIGHTS));
    let numbers: Vec<u64> = keys
        .iter()
        .map(|key| key.split('_').nth(2).unwrap().parse().unwrap())
        .collect();
    let body = json!({"people": numbers}).to_string();
    let path = format!("/v1/boundary/entrust?in={place}");
    town.client().post(&path, &body).expect(200);
    keys.iter()
        .map(|key| Client::new(town.address, key))
        .collect()
}

fn everything_takes_its_own_right_and_no_other() {
    let town = town();
    let mut nobody = Client::new(town.address, "");
    let denied = nobody.get("/v1/me").expect(401);
    for right in RIGHTS {
        let others: Vec<&str> = RIGHTS.into_iter().filter(|other| *other != right).collect();
        let with = town.person("", &format!("only {right}"), &[right]);
        let without = town.person("", &format!("no {right}"), &others);
        let mut with = Client::new(town.address, &with);
        let mut without = Client::new(town.address, &without);
        for (_, method, path, body) in NEEDS.iter().filter(|(needs, ..)| *needs == right) {
            let refused = without.ask(method, path, &[], body);
            assert_eq!(refused.expect(403), denied, "{method} {path}");
            let done = with.ask(method, path, &[], body);
            assert_ne!(done.status, 403, "{method} {path}: {}", done.body);
        }
    }
}

fn every_bad_key_hears_the_same() {
    let town = town();
    let gone = town.person("", "gone", &RIGHTS);
    let number = gone.split('_').nth(2).unwrap();
    town.client()
        .delete(&format!("/v1/people/{number}"))
        .expect(200);
    let (start, _) = town.key.rsplit_once('_').unwrap();
    let wrong_secret = format!("{start}_{}", "a".repeat(64));
    let nobody = format!("colossal_0_999999_{}", "5".repeat(64));
    let elsewhere = format!("colossal_999999_0_{}", "5".repeat(64));
    let mut heard = Vec::new();
    for key in ["", "nonsense", &gone, &wrong_secret, &nobody, &elsewhere] {
        for path in ["/v1/me", "/v1/agents/anna", "/v1/agents/nobody"] {
            let reply = Client::new(town.address, key).get(path);
            assert_eq!(reply.status, 401, "{key} {path}");
            heard.push(reply.body);
        }
    }
    // Without a key nobody hears which addresses there are.
    let nowhere = Client::new(town.address, "").get("/v1/nothing");
    assert_eq!(nowhere.status, 401);
    heard.push(nowhere.body);
    // Two keys are none, even if both are good.
    let again = format!("Authorization: Bearer {}", town.key);
    let twice = town.client().ask("GET", "/v1/me", &[&again], "");
    assert_eq!(twice.status, 401);
    heard.push(twice.body);
    heard.dedup();
    assert_eq!(heard.len(), 1, "{heard:?}");
}

fn nobody_reaches_out_of_their_own_boundary() {
    let town = town();
    let key = town.person("support", "eve", &RIGHTS);
    let mut eve = Client::new(town.address, &key);
    assert_eq!(eve.get("/v1/agents").expect(200)["items"], json!([]));
    assert_eq!(eve.get("/v1/agents/anna").code(), "no_agent");
    assert_eq!(eve.get("/v1/agents?in=..").code(), "no_boundary");
    // Only the outermost boundary has to do with machines.
    assert_eq!(eve.get("/v1/cluster").status, 403);
    assert_eq!(eve.get("/metrics").status, 403);
}

fn a_private_inside_looks_the_same_whatever_is_there() {
    let town = town();
    let mut inside = entrust(&town, "support").remove(0);
    inside.put("/v1/programs/assistant", COUNTS).expect(200);
    let hello = r#"{"text": "hello", "program": "assistant"}"#;
    inside
        .post("/v1/agents/hidden/messages?wait=30", hello)
        .expect(200);
    boundary(&mut inside, "deep");
    let mut above = town.client();
    let mut heard = |method: &str, path: &str, name: &str, body: &str| {
        let reply = above.ask(method, &path.replace("NAME", name), &[], body);
        (reply.status, reply.body.replace(name, "NAME"))
    };
    for (method, path, body) in [
        ("GET", "/v1/agents/NAME?in=support", ""),
        ("GET", "/v1/agents/NAME/why?in=support", ""),
        ("GET", "/v1/agents/NAME/values?in=support", ""),
        ("GET", "/v1/agents?in=support/@NAME", ""),
        (
            "POST",
            "/v1/agents/NAME/messages?in=support",
            r#"{"text": "x"}"#,
        ),
        ("POST", "/v1/agents/NAME/hold?in=support", ""),
        ("DELETE", "/v1/agents/NAME?in=support", ""),
    ] {
        let (there, missing) = (
            heard(method, path, "hidden", body),
            heard(method, path, "absent", body),
        );
        assert_eq!(there, missing, "{method} {path}");
        assert!(there.0 >= 400, "{method} {path}: {there:?}");
    }
    for path in ["/v1/agents?in=support/NAME", "/v1/boundary?in=support/NAME"] {
        let (there, missing) = (
            heard("GET", path, "deep", ""),
            heard("GET", path, "none", ""),
        );
        assert_eq!(there, missing, "{path}");
        assert_eq!(there.0, 404, "{path}");
    }
}

fn what_waits_elsewhere_looks_the_same_as_what_is_nowhere() {
    let town = town();
    boundary(&mut town.client(), "sales");
    let mut inside = entrust(&town, "support").remove(0);
    let program = script::program(&town.providers);
    inside.put("/v1/programs/assistant", &program).expect(200);
    let ask = r#"{"text": "ask who is there?", "program": "assistant"}"#;
    inside.post("/v1/agents/hidden/messages", ask).expect(202);
    let mut item = Value::Null;
    wait_until(|| {
        let stuck = inside.get("/v1/stuck").expect(200);
        item = stuck["items"].get(0).cloned().unwrap_or_default();
        item.is_object()
    });
    let there = item["question"].as_str().unwrap().to_owned();
    let request = "0".repeat(64);
    let answer = json!({"text": "me"}).to_string();
    let decide = json!({"request": request}).to_string();
    let settle = r#"{"happened": false, "cost": "0"}"#;
    // One of another agent, and one of another turn of this one.
    let nowhere = [0, 2].map(|part| {
        let mut parts: Vec<_> = there.split('-').collect();
        parts[part] = "9";
        parts.join("-")
    });
    let eve = town.person("sales", "eve", &RIGHTS);
    for mut other in [town.client(), Client::new(town.address, &eve)] {
        for (method, path, body) in [
            ("GET", "/v1/questions/ID", ""),
            ("POST", "/v1/questions/ID", &*answer),
            ("POST", "/v1/calls/ID/agree", &decide),
            ("POST", "/v1/calls/ID/refuse", &decide),
            ("POST", "/v1/calls/ID", settle),
        ] {
            let mut heard = |id: &str| {
                let reply = other.ask(method, &path.replace("ID", id), &[], body);
                (reply.status, reply.body.replace(id, "ID"))
            };
            let hidden = heard(&there);
            assert_eq!(hidden.0, 404, "{method} {path}: {hidden:?}");
            for id in &nowhere {
                assert_eq!(hidden, heard(id), "{method} {path} {id}");
            }
        }
    }
    let path = format!("/v1/questions/{there}");
    inside.post(&path, &answer).expect(200);
}

fn a_private_boundary_can_be_shown_and_hidden_again() {
    let town = town();
    let mut inside = entrust(&town, "support");
    let mut above = town.client();
    let agents = "/v1/agents?in=support";
    assert_eq!(above.get(agents).code(), "private");
    assert_eq!(
        above.post("/v1/boundary/look?in=support", "").code(),
        "wrong_state"
    );
    let key = r#"{"key": "a-key-of-a-provider"}"#;
    let put_key =
        |client: &mut Client, place: &str| client.put(&format!("/v1/tool-keys/crm{place}"), key);
    assert_eq!(put_key(&mut above, "?in=support").code(), "private");
    let allow = "/v1/boundary/own-tools/allow?in=support";
    above.post(allow, "").expect(200);
    put_key(&mut inside[0], "").expect(200);
    inside[0].post("/v1/boundary/show", "").expect(200);
    // To be shown something is no right to change it.
    assert_eq!(put_key(&mut above, "?in=support").code(), "private");
    // Whoever looks has to say so first.
    assert_eq!(above.get(agents).code(), "private");
    above.post("/v1/boundary/look?in=support", "").expect(200);
    above.get(agents).expect(200);
    inside[1].post("/v1/boundary/hide", "").expect(200);
    assert_eq!(above.get(agents).code(), "private");
    // It can still be stopped from above.
    above.post("/v1/boundary/pause?in=support", "").expect(200);
}

fn whoever_drew_their_own_secret_is_the_only_one_who_has_the_key() {
    let town = town();
    let secret = "3".repeat(64);
    // As `docs/http.md` has it made, by `openssl`.
    let hash = "79bd7d7fd684b399857c582b1b7172ddf277d4fe1b027ec52b28da3ae381e675";
    let body = json!({"name": "clara", "rights": ["read"], "secret_hash": hash});
    let mut client = town.client();
    let added: Value = client.post("/v1/people", &body.to_string()).expect(200);
    let start = added["key"].as_str().unwrap();
    assert!(start.ends_with('_'), "{start}");
    let mut clara = Client::new(town.address, &format!("{start}{secret}"));
    assert_eq!(clara.get("/v1/me").expect(200)["name"], "clara");
    Client::new(town.address, start).get("/v1/me").expect(401);
}

fn a_new_key_is_shown_once() {
    let town = town();
    let mut client = town.client();
    let body = r#"{"name": "shop", "rights": ["write"]}"#;
    let first = client.post("/v1/people", body);
    let id = first.expect(200)["id"].as_str().unwrap().to_owned();
    let header = format!("Idempotency-Key: {id}");
    let again = client.ask("POST", "/v1/people", &[&header], body);
    assert_eq!((again.status, &*again.code()), (409, "key_shown"));
    assert!(!again.body.contains("colossal_"), "{}", again.body);
    let people = client.get("/v1/people").expect(200);
    assert_eq!(people["items"].as_array().unwrap().len(), 2, "{people}");
}
