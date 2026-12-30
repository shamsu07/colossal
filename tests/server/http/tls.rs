//! A reply over TLS and HTTP/2, heard by `curl`.

use std::process::Command;

use serde_json::json;

use super::town::Town;
use crate::Test;
use crate::machines::Machines;
use crate::people::ask_one;
use crate::wire::Wish;

pub(crate) const TESTS: &[Test] = tests![a_reply_streams_over_http_2];

fn a_reply_streams_over_http_2() {
    let town = Town::on(Machines::start(1));
    town.furnish();
    let mut machines = town.machines;
    let certificate = machines.certify_doors();
    machines.kill(1);
    machines.begin(1);
    ask_one(&mut machines, 1, || Wish::FindBoundaries(Vec::new()));
    let body = json!({"text": "hello", "program": "assistant"}).to_string();
    let heard = Command::new("curl")
        .args(["--silent", "--max-time", "60", "--http2", "--cacert"])
        .arg(certificate)
        .arg("--resolve")
        .arg(format!("node-1.colossal:{}:127.0.0.1", town.address.port()))
        .args(["--header", &format!("Authorization: Bearer {}", town.key)])
        .args(["--header", "Accept: text/event-stream", "--data", &body])
        .arg(format!(
            "https://node-1.colossal:{}/v1/agents/anna/messages",
            town.address.port()
        ))
        .output()
        .unwrap();
    let heard = String::from_utf8(heard.stdout).unwrap();
    assert_eq!(heard.matches("event: request").count(), 2, "{heard}");
    assert!(heard.contains(r#""reply":"you said: hello""#), "{heard}");
}
