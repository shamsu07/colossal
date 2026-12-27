//! Every code that `docs/http.md` has, from the outside where that is possible.

use std::collections::BTreeSet;

use colossal_door::Code;
use serde_json::{Value, json};

use super::town::Town;
use crate::Test;
use crate::client::{Client, Reply};
use crate::health::FULL;
use crate::machines::Child;
use crate::people::ask_one;
use crate::wire::Wish;

pub(crate) const TESTS: &[Test] = tests![every_code_is_met,];

/// Those that a test elsewhere provokes, with where.
const ELSEWHERE: [(Code, &str); 10] = [
    (Code::AskAgain, "messages"),
    (Code::MadeByAgent, "server::desk::tests"),
    (Code::TooSlow, "serve::tests, on a clock of its own"),
    (Code::TooMany, "serve::tests, with 10,000 requests"),
    (Code::NameMeets, "takes two names with the same hash"),
    (Code::Broken, "takes a fault of ours"),
    (Code::RunsOthersPrograms, "walls"),
    (Code::OtherTool, "walls"),
    (Code::NoOwnTools, "walls"),
    (Code::OtherRequest, "calls"),
];

const RIGHTS: [&str; 5] = ["read", "write", "operate", "build", "rule"];

struct Tour {
    town: Town,
    client: Client,
    met: BTreeSet<&'static str>,
}

impl Tour {
    /// Asks, and expects this.
    fn meet(&mut self, code: Code, (method, path): (&str, &str), body: &str) -> Reply {
        let reply = self.client.ask(method, path, &[], body);
        self.check(code, &reply);
        reply
    }

    fn check(&mut self, code: Code, reply: &Reply) {
        assert_eq!(
            (reply.status, &*reply.code()),
            (code.status(), code.word()),
            "{}",
            reply.body
        );
        self.met.insert(code.word());
    }

    fn does(&mut self, method: &str, path: &str, body: &str) -> Value {
        let reply = self.client.ask(method, path, &[], body);
        assert!(reply.status < 300, "{method} {path}: {}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn says(&mut self, agent: &str, text: &str) {
        let body = json!({"text": text, "program": "assistant"}).to_string();
        let path = format!("/v1/agents/{agent}/messages?wait=30");
        self.does("POST", &path, &body);
    }
}

fn every_code_is_met() {
    let town = Town::new();
    town.furnish();
    let client = town.client();
    let mut tour = Tour {
        town,
        client,
        met: BTreeSet::new(),
    };
    tour.says("anna", "hello");
    tour.does("POST", "/v1/boundaries", r#"{"name": "support"}"#);
    requests(&mut tour);
    missing(&mut tour);
    clashes(&mut tour);
    limits(&mut tour);
    people(&mut tour);
    faults(&mut tour);
    for code in Code::ALL {
        let is_elsewhere = ELSEWHERE.iter().any(|(other, _)| other == code);
        let is_met = tour.met.contains(code.word());
        assert_ne!(is_met, is_elsewhere, "{code:?}");
    }
}

fn requests(tour: &mut Tour) {
    let messages = ("POST", "/v1/agents/anna/messages");
    for body in [
        "",
        "{",
        "[]",
        r#"{"txt": "x"}"#,
        r#"{"text": "x", "limit": {}}"#,
    ] {
        tour.meet(Code::BadRequest, messages, body);
    }
    for path in [
        "/v1/agents?limit=0",
        "/v1/agents?lmit=5",
        "/v1/agents?after=nonsense",
        "/v1/agents?in=a//b",
        "/v1/me?in=support",
    ] {
        tour.meet(Code::BadRequest, ("GET", path), "");
    }
    let long = "n".repeat(257);
    let body = json!({"name": long}).to_string();
    tour.meet(Code::BadName, ("POST", "/v1/boundaries"), &body);
    let tool =
        r#"{"address": "https://a.example/", "price": {"each": "0"}, "answer_bytes": 9000000}"#;
    tour.meet(Code::BadTool, ("PUT", "/v1/tools/big"), tool);
    let key = r#"{"key": "short"}"#;
    tour.meet(Code::BadToolKey, ("PUT", "/v1/tool-keys/crm"), key);
    let program = ("PUT", "/v1/programs/other");
    let refused = tour.meet(Code::BadProgram, program, "! line 1: it throws");
    assert!(refused.body.contains("line 1"), "{}", refused.body);
    let nothing = tour.meet(Code::NoRoute, ("GET", "/v1/nothing"), "");
    assert_eq!(nothing.header("allow"), None);
    let wrong = tour.meet(Code::WrongMethod, ("PATCH", "/v1/agents/anna"), "");
    assert_eq!(wrong.header("allow"), Some("GET, DELETE"));
}

fn missing(tour: &mut Tour) {
    let no_call = "/v1/calls/1-1-1-1-1-1";
    let settled = r#"{"happened": false, "cost": "0"}"#;
    let version = r#"{"version": 7}"#;
    let request = "/v1/requests/0198c5f0-0000-7000-8000-000000000001";
    for (code, method, path, body) in [
        (Code::NoBoundary, "GET", "/v1/agents?in=nowhere", ""),
        (Code::NoAgent, "GET", "/v1/agents/nobody", ""),
        (Code::NoProgram, "GET", "/v1/programs/nothing", ""),
        (
            Code::NoVersion,
            "PUT",
            "/v1/programs/assistant/current",
            version,
        ),
        (Code::NoTool, "GET", "/v1/tools/nothing", ""),
        (Code::NoToolKey, "DELETE", "/v1/tool-keys/nothing", ""),
        (Code::NoValue, "GET", "/v1/agents/anna/values/nothing", ""),
        (Code::NoPerson, "DELETE", "/v1/people/99999", ""),
        (Code::NoRequest, "GET", request, ""),
        (Code::NoCall, "POST", no_call, settled),
    ] {
        tour.meet(code, (method, path), body);
    }
}

fn clashes(tour: &mut Tour) {
    let support = r#"{"name": "support"}"#;
    tour.meet(Code::Exists, ("POST", "/v1/boundaries"), support);
    tour.meet(Code::InUse, ("DELETE", "/v1/programs/assistant"), "");
    tour.meet(Code::NotHeld, ("POST", "/v1/agents/anna/resume"), "");
    tour.does("POST", "/v1/agents/anna/hold", "");
    tour.meet(Code::Held, ("POST", "/v1/agents/anna/hold"), "");
    tour.does("POST", "/v1/agents/anna/resume", "");
    let turn = r#"{"turn": 99}"#;
    tour.meet(Code::Past, ("POST", "/v1/agents/anna/end-turn"), turn);
    tour.meet(
        Code::WrongState,
        ("POST", "/v1/boundary/look?in=support"),
        "",
    );
    tour.does("POST", "/v1/boundaries?in=support", r#"{"name": "inner"}"#);
    let deeper = r#"{"door": "out", "from": "support/inner"}"#;
    let open = ("POST", "/v1/boundary/doors/open");
    tour.meet(Code::NotInside, open, deeper);
}

fn limits(tour: &mut Tour) {
    let long = json!({"text": "x".repeat((1 << 20) + 1)}).to_string();
    let messages = ("POST", "/v1/agents/anna/messages");
    tour.meet(Code::TooLarge, messages, &long);
    let one = r#"{"name": "one", "limits": {"agents": 0, "bytes": 5000}}"#;
    tour.does("POST", "/v1/boundaries", one);
    let new = r#"{"name": "eve", "program": "assistant", "text": "x"}"#;
    let refused = tour.meet(Code::TooManyAgents, ("POST", "/v1/agents?in=one"), new);
    assert!(refused.body.contains(r#""in":"one""#), "{}", refused.body);
    let program = ("PUT", "/v1/programs/long?in=one");
    tour.meet(Code::NoRoom, program, &"x".repeat(10_000));
    let mut path = String::new();
    loop {
        let to = format!("/v1/boundaries?in={path}");
        let reply = tour.client.post(&to, r#"{"name": "deep"}"#);
        if reply.status != 200 {
            tour.check(Code::TooDeep, &reply);
            break;
        }
        path += if path.is_empty() { "deep" } else { "/deep" };
        assert!(path.len() < 500, "it has no end");
    }
    let tool = r#"{"address": "https://a.example/", "price": {"each": "0"}}"#;
    for index in 0..colossal_core::limits::TOOLS {
        tour.does("PUT", &format!("/v1/tools/t{index}?in=support"), tool);
    }
    let more = ("PUT", "/v1/tools/more?in=support");
    tour.meet(Code::TooManyTools, more, tool);
    let key = r#"{"key": "a-key-of-a-provider"}"#;
    for index in 0..colossal_core::limits::TOOL_KEYS {
        tour.does("PUT", &format!("/v1/tool-keys/k{index}?in=support"), key);
    }
    let more = ("PUT", "/v1/tool-keys/more?in=support");
    tour.meet(Code::TooManyToolKeys, more, key);
}

fn people(tour: &mut Tour) {
    let mut nobody = Client::new(tour.town.address, "");
    let unknown = nobody.get("/v1/me");
    tour.check(Code::NoKey, &unknown);
    let reader = tour.town.person("", "reader", &["read"]);
    let mut reader = Client::new(tour.town.address, &reader);
    let refused = reader.post("/v1/agents/anna/hold", "");
    tour.check(Code::NoRight, &refused);
    tour.meet(Code::OwnKey, ("DELETE", "/v1/people/0"), "");
    let entrust = ("POST", "/v1/boundary/entrust?in=support");
    let keys = ["clara", "dan"].map(|name| tour.town.person("support", name, &RIGHTS));
    let number = |key: &String| key.split('_').nth(2).unwrap().parse::<u64>().unwrap();
    let one = json!({"people": [number(&keys[0])]}).to_string();
    let refused = tour.client.ask(entrust.0, entrust.1, &[], &one);
    assert!(refused.status >= 400, "{}", refused.body);
    let same = json!({"people": [number(&keys[0]), number(&keys[0])]}).to_string();
    tour.meet(Code::NotInCharge, entrust, &same);
    let both = json!({"people": keys.each_ref().map(number)}).to_string();
    tour.does(entrust.0, entrust.1, &both);
    tour.meet(Code::Private, ("GET", "/v1/agents?in=support"), "");
}

fn faults(tour: &mut Tour) {
    let body = r#"{"name": "shop", "rights": ["read"]}"#;
    let added = tour.client.post("/v1/people", body);
    let header = format!(
        "Idempotency-Key: {}",
        added.header("idempotency-key").unwrap()
    );
    let again = tour.client.ask("POST", "/v1/people", &[&header], body);
    tour.check(Code::KeyShown, &again);
    let other = r#"{"text": "x"}"#;
    let path = "/v1/agents/anna/messages";
    let reused = tour.client.ask("POST", path, &[&header], other);
    tour.check(Code::RequestReused, &reused);
    let old = "Idempotency-Key: 0198c5f0-0000-7000-8000-000000000001";
    let expired = tour.client.ask("POST", path, &[old], other);
    tour.check(Code::RequestExpired, &expired);

    // Nobody can say whether a program is good while no worker starts.
    let machines = &tour.town.machines;
    machines.forbid_workers(1);
    while machines.kill_child(1, Child::Worker) {}
    let busy = tour.meet(Code::Busy, ("PUT", "/v1/programs/late"), "a program");
    assert!(busy.header("retry-after").is_some());

    let machines = &mut tour.town.machines;
    machines.begin_again(1, FULL);
    ask_one(machines, 1, || Wish::FindBoundaries(Vec::new()));
    tour.client = tour.town.client();
    tour.meet(
        Code::Full,
        ("POST", "/v1/boundaries"),
        r#"{"name": "late"}"#,
    );
    tour.does("DELETE", "/v1/agents/anna", "");
}
