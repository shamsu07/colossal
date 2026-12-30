//! What agents and people say to each other is any JSON, and stays the value that it is.

use serde_json::{Value, json};

use super::town::Town;
use crate::agents::with_javascript;
use crate::client::{Client, Reply, wait_until};
use crate::{Needs, Test};

pub(crate) const TESTS: &[Test] = &[
    (
        "values_go_through_an_agent_in_javascript_as_they_are",
        Needs::Engine,
        values_go_through_an_agent_in_javascript_as_they_are,
    ),
    (
        "json_over_several_lines_is_one_event",
        Needs::Nothing,
        json_over_several_lines_is_one_event,
    ),
    (
        "a_question_is_there_by_its_name_for_those_who_may_read",
        Needs::Nothing,
        a_question_is_there_by_its_name_for_those_who_may_read,
    ),
];

/// Keeps what it hears, asks a person just that, and replies with what they say.
const ECHO: &str = r#"
const { agent, ask } = process.getBuiltinModule("colossal");
agent(async (message, { state }) => {
  state.set("it", message);
  state.list("all").append(message);
  return ask(message, { deadline: Date.now() + 600_000 });
});
"#;

const VALUES: [&str; 9] = [
    r#""42""#,
    "42",
    r#""{\"table\": 4}""#,
    r#"{"table":4,"at":[true,null]}"#,
    "null",
    r#""null""#,
    "0.12345678901234568",
    r#""""#,
    r#""Größe \\ \"\n🦏""#,
];

fn values_go_through_an_agent_in_javascript_as_they_are() {
    let town = Town::on(with_javascript(1));
    let mut client = town.client();
    client.put("/v1/programs/echo", ECHO).expect(200);
    let anna = "/v1/agents/anna";
    for (index, value) in VALUES.into_iter().enumerate() {
        let said = format!(r#"{{"text": {value}, "program": "echo"}}"#);
        let message = client.post(&format!("{anna}/messages"), &said);
        let id = message.expect(202)["id"].clone();
        let question = question(&mut client);
        let has = |reply: Reply, field: &str| {
            let right = format!(r#""{field}":{value}"#);
            assert!(reply.body.contains(&right), "{right} in {}", reply.body);
        };
        has(client.get(anna), "text");
        has(client.get(&question), "text");
        client.post(&question, &said_alone(value)).expect(200);
        let request = format!("/v1/requests/{}?wait=30", id.as_str().unwrap());
        has(client.get(&request), "reply");
        has(client.get(&format!("{anna}/turns")), "reply");
        has(client.get(&format!("{anna}/values/it")), "value");
        let items = client.get(&format!("{anna}/lists/all?from={index}"));
        let right = format!(r#""items":[{value}]"#);
        assert!(items.body.contains(&right), "{right} in {}", items.body);
    }
    // What is no JSON is no message.
    let wrong = client.post(&format!("{anna}/messages"), r#"{"text": It left}"#);
    assert_eq!((wrong.status, &*wrong.code()), (400, "bad_request"));
}

fn said_alone(value: &str) -> String {
    format!(r#"{{"text": {value}}}"#)
}

/// Where the question is that anna asks, once she does.
fn question(client: &mut Client) -> String {
    let mut wait = Value::Null;
    wait_until(|| {
        let agent = client.get("/v1/agents/anna").expect(200);
        wait = agent.pointer("/waits/0").cloned().unwrap_or_default();
        wait["for"] == "answer"
    });
    format!("/v1/questions/{}", wait["question"].as_str().unwrap())
}

fn json_over_several_lines_is_one_event() {
    let town = Town::new();
    let mut client = town.client();
    let program = "{\"status\":\"done\",\"result\":{\n  \"a\":\r\n1,\r\"b\": 2},\"effects\":[]}";
    client.put("/v1/programs/lines", program).expect(200);
    let body = r#"{"text": "hello", "program": "lines"}"#;
    let path = "/v1/agents/anna/messages";
    client.send("POST", path, &["Accept: text/event-stream"], body);
    client.head();
    let mut settled = String::new();
    wait_until(|| {
        settled = client.line();
        settled.contains("answered")
    });
    assert!(!settled.contains('\r'), "{settled:?}");
    let data: Value = serde_json::from_str(settled.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(data["reply"], json!({"a": 1, "b": 2}));
}

fn a_question_is_there_by_its_name_for_those_who_may_read() {
    let town = Town::new();
    town.furnish();
    let mut client = town.client();
    client
        .post("/v1/boundaries", r#"{"name": "other"}"#)
        .expect(200);
    let body = r#"{"text": "ask how many?", "program": "assistant"}"#;
    client.post("/v1/agents/anna/messages", body).expect(202);
    let path = question(&mut client);
    let shown = client.get(&path).expect(200);
    assert_eq!(
        shown,
        client.get("/v1/stuck").expect(200)["items"][0],
        "it is the same everywhere"
    );
    assert_eq!(shown["text"], "how many?");

    let mut stranger = Client::new(town.address, &town.person("other", "eve", &["read"]));
    assert_eq!(stranger.get(&path).code(), "no_call");
    let mut writer = Client::new(town.address, &town.person("", "ben", &["write"]));
    assert_eq!(writer.get(&path).code(), "denied");
    writer.post(&path, &said_alone("7")).expect(200);
    assert_eq!(client.get(&path).code(), "no_call");
}
