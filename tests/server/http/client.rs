//! What only those need who talk to a server and not just to its door.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use colossal_door::RequestName;
use serde_json::{Value, json};

use crate::client::{Client, PATIENCE, Reply};
use crate::people::now;

/// A message to an agent, which can be sent as often as one likes.
pub(crate) struct Message {
    agent: String,
    text: String,
    id: RequestName,
}

impl Message {
    pub(crate) fn new(agent: &str, text: &str) -> Self {
        static LAST: AtomicU64 = AtomicU64::new(0);
        Self {
            agent: agent.to_owned(),
            text: text.to_owned(),
            id: RequestName::new(now(), LAST.fetch_add(1, Ordering::Relaxed)),
        }
    }

    /// A request on a connection of its own, with these parameters and lines of its head.
    pub(crate) fn bytes(&self, key: &str, parameters: &str, headers: &str) -> Vec<u8> {
        let Self { agent, text, id } = self;
        let body = json!({"text": text, "program": "assistant"}).to_string();
        let length = body.len();
        let request = format!(
            "POST /v1/agents/{agent}/messages{parameters} HTTP/1.1\r\nHost: x\r\n\
             Authorization: Bearer {key}\r\nIdempotency-Key: {id}\r\nConnection: close\r\n\
             {headers}Content-Length: {length}\r\n\r\n{body}"
        );
        request.into_bytes()
    }
}

impl Client {
    pub(crate) fn put(&mut self, path: &str, body: &str) -> Reply {
        self.ask("PUT", path, &[], body)
    }

    pub(crate) fn delete(&mut self, path: &str) -> Reply {
        self.ask("DELETE", path, &[], "")
    }

    /// The name and data of the next event of a stream. None at its end.
    pub(crate) fn event(&mut self) -> Option<(String, Value)> {
        let start = Instant::now();
        let mut name = String::new();
        loop {
            // A silent stream still sends comments.
            assert!(start.elapsed() < PATIENCE, "no event comes");
            let chunk_or_line = self.line();
            if chunk_or_line == "0" {
                self.line();
                return None;
            }
            if let Some(event) = chunk_or_line.strip_prefix("event: ") {
                event.clone_into(&mut name);
            }
            if let Some(data) = chunk_or_line.strip_prefix("data: ") {
                return Some((name, serde_json::from_str(data).unwrap()));
            }
        }
    }
}
