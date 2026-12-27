//! What only those need who talk to a server and not just to its door.

use serde_json::Value;

use crate::client::{Client, Reply};

impl Client {
    pub(crate) fn put(&mut self, path: &str, body: &str) -> Reply {
        self.ask("PUT", path, &[], body)
    }

    pub(crate) fn delete(&mut self, path: &str) -> Reply {
        self.ask("DELETE", path, &[], "")
    }

    /// The name and data of the next event of a stream. None at its end.
    pub(crate) fn event(&mut self) -> Option<(String, Value)> {
        let mut name = String::new();
        loop {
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
