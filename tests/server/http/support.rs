//! An agent of `sdk/examples`, as its author would bundle it, in the engine that we build.

use std::fs;
use std::io::Write as _;
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;

use colossal_gateway::testing::{Provider, Then, response};
use serde_json::{Value, json};

use super::town::Town;
use crate::agents::with_javascript;
use crate::client::{Client, wait_until};
use crate::machines::Child;
use crate::{Needs, Test};

pub(crate) const TESTS: &[Test] = &[(
    "support_in_javascript_pays_back_once_after_a_persons_yes",
    Needs::Engine,
    support_in_javascript_pays_back_once_after_a_persons_yes,
)];

const KEY: &str = "the-key-of-the-provider";

fn support_in_javascript_pays_back_once_after_a_persons_yes() {
    let town = Town::on(with_javascript(3));
    let provider = Provider::new(answer);
    let address = |path: &str| format!("http://{}/{path}/", provider.address);
    town.put_tool("crm", &address("crm"), "repeat");
    town.put_tool("payments", &address("payments"), "once");
    let mut client = town.client();
    let key = json!({"key": KEY}).to_string();
    client.put("/v1/tool-keys/anthropic", &key).expect(200);
    let model = json!({
        "address": address("v1"), "sending": "repeat", "price": {"each": "0.01"},
        "key": {"name": "anthropic", "header": "x-api-key"},
    });
    client
        .put("/v1/tools/anthropic", &model.to_string())
        .expect(200);
    // The library knows the real one's address.
    let model = format!("http://{}", provider.address);
    let program = support().replace("https://api.anthropic.com", &model);
    client.put("/v1/programs/support", &program).expect(200);

    let body = json!({"text": "I want my money back", "program": "support"}).to_string();
    let mut customer = Client::new(town.machines.door(2), &town.key);
    customer.send("POST", "/v1/agents/anna/messages?wait=60", &[], &body);
    let mut question = Value::Null;
    wait_until(|| {
        question = client.get("/v1/stuck").expect(200)["items"][0].clone();
        question.is_object()
    });
    let right = json!({"title": "Pay this back?", "order": "17", "dollars": 840});
    assert_eq!(question["text"], right);
    // Whatever the program knew is gone, and it runs again from the answers that are saved.
    for id in 1..=3 {
        town.machines.kill_child(id, Child::Worker);
    }
    let path = format!("/v1/questions/{}", question["question"].as_str().unwrap());
    client.post(&path, r#"{"text": "yes"}"#).expect(200);
    assert_eq!(customer.reply().expect(200)["reply"], "It is paid back.");
    let heard = provider.heard();
    let paid = heard
        .iter()
        .filter(|(_, request)| request.starts_with("POST /payments/refunds"));
    assert_eq!(paid.count(), 1);
}

/// One script of the example and all that it imports.
fn support() -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let folder = tempfile::tempdir().unwrap();
    let out = folder.path().join("support.js");
    let mut bundle = Command::new("node");
    bundle.arg(root.join("sdk/src/bundle/cli.ts"));
    bundle
        .arg(root.join("sdk/examples/support.ts"))
        .arg("--out")
        .arg(&out);
    let bundled = bundle.output().unwrap();
    assert!(
        bundled.status.success(),
        "{}",
        String::from_utf8_lossy(&bundled.stderr)
    );
    fs::read_to_string(out).unwrap()
}

/// The model looks at the customer, pays back, and says so. It goes by what it has done so far.
fn answer(request: &str, stream: &mut TcpStream) -> Then {
    let body = if request.starts_with("POST /v1/messages") {
        assert!(request.contains(KEY));
        let content = match request.matches(r#""tool_result""#).count() {
            0 => {
                json!({"type": "tool_use", "id": "a", "name": "customer", "input": {"email": "a@b.example"}})
            }
            1 => {
                json!({"type": "tool_use", "id": "b", "name": "refund", "input": {"order": "17", "dollars": 840}})
            }
            _ => json!({"type": "text", "text": "It is paid back."}),
        };
        let stop = if content["type"] == "text" {
            "end_turn"
        } else {
            "tool_use"
        };
        let message = json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "claude",
            "content": [content], "stop_reason": stop, "stop_sequence": null,
            "usage": {"input_tokens": 10, "output_tokens": 10},
        });
        message.to_string()
    } else {
        "order 17".to_owned()
    };
    let answer = response(200, "content-type: application/json\r\n", &body);
    // The gateway may be gone.
    let _ = stream.write_all(answer.as_bytes());
    Then::Keep
}
