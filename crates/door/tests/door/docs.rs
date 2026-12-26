//! The examples in `docs/http.md`, played one after the other.
//!
//! Ids, numbers of records and times are others each time. Each is learned where it first stands, and
//! has to be the same wherever the document has it again.

use std::collections::HashMap;

use serde_json::Value;

use crate::client::Client;
use crate::live::delta;
use crate::town::Town;

const DOCS: &str = include_str!("../../../../docs/http.md");

/// The fields whose values are others each time.
const LEARNED: [&str; 11] = [
    "bytes", "call", "goes", "id", "key", "person", "question", "record", "since", "until",
    "version",
];

struct Example {
    method: String,
    path: String,
    headers: Vec<String>,
    body: String,
    status: u16,
    answer: String,
}

#[derive(Default)]
struct Reader {
    /// What stands for what in the document.
    learned: HashMap<String, String>,
}

#[test]
fn the_examples_in_the_documentation_are_true() {
    let town = Town::new();
    let tool = |name: &str, tool| {
        let tool = colossal_door::view::Tool::from(tool);
        let tool = serde_json::to_string(&tool).unwrap();
        town.client()
            .put(&format!("/v1/tools/{name}"), &tool)
            .expect(200);
    };
    tool(
        "claude",
        crate::script::tool(crate::script::MODEL, colossal_core::Sending::Repeat),
    );
    let mut reader = Reader::default();
    let mut wrong = Vec::new();
    for example in DOCS.split("```http\n").skip(1) {
        let example = Example::read(example.split("\n```").next().unwrap());
        if let Err(error) = reader.play(&town, &example) {
            wrong.push(format!("{} {}: {error}", example.method, example.path));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

impl Example {
    fn read(text: &str) -> Self {
        let (request, answer) = text.split_once("\n\n").unwrap();
        let mut lines = request.lines();
        let (method, path) = lines.next().unwrap().split_once(' ').unwrap();
        let is_header = |line: &&str| line.starts_with("Accept: ");
        let (headers, body): (Vec<&str>, Vec<&str>) = lines.partition(is_header);
        let (status, answer) = answer.split_once('\n').unwrap();
        Self {
            method: method.to_owned(),
            path: path.to_owned(),
            headers: headers.into_iter().map(str::to_owned).collect(),
            body: body.join("\n"),
            status: status.parse().unwrap(),
            answer: answer.to_owned(),
        }
    }
}

impl Reader {
    fn play(&mut self, town: &Town, example: &Example) -> Result<(), String> {
        let mut client = town.client();
        let (path, body) = (self.fill(&example.path), self.fill(&example.body));
        let headers: Vec<&str> = example.headers.iter().map(|header| &**header).collect();
        client.send(&example.method, &path, &headers, &body);
        if example.answer.starts_with("event: ") {
            client.head();
            return self.watch(town, &mut client, &example.answer);
        }
        let reply = client.reply();
        let found: Value = serde_json::from_str(&reply.body).unwrap();
        let right: Value = serde_json::from_str(&example.answer).unwrap();
        if reply.status != example.status {
            return Err(format!("{}: {found:#}", reply.status));
        }
        self.compare("", &right, &found)
            .map_err(|wrong| format!("{wrong} in {found:#}"))?;
        if body.contains("Book the usual table.") {
            town.world.lose(town.world.next_call());
        }
        Ok(())
    }

    /// The model says what the events in the document have.
    fn watch(&mut self, town: &Town, client: &mut Client, events: &str) -> Result<(), String> {
        let (mut attempt, mut at) = (None, 0);
        for event in events.split("\n\n") {
            let (name, data) = event.split_once('\n').unwrap();
            let right: Value = serde_json::from_str(data.trim_start_matches("data: ")).unwrap();
            if let Some(text) = right["text"].as_str() {
                let attempt = *attempt.get_or_insert_with(|| town.world.next_call());
                let piece = delta(text);
                let length = piece.len() as u64;
                town.post.piece(attempt, at, piece);
                at += length;
            } else if let Some(reply) = right["reply"].as_str() {
                town.world.answer(attempt.unwrap(), reply);
            }
            let (found_name, found) = client.event().ok_or("the stream ended")?;
            if name != format!("event: {found_name}") {
                return Err(format!("{found_name}: {found}"));
            }
            self.compare("", &right, &found)?;
        }
        Ok(())
    }

    /// Puts what was learned in its place.
    fn fill(&self, text: &str) -> String {
        let is_word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let mut filled = String::new();
        let mut rest = text;
        while !rest.is_empty() {
            let end = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
            let (word, after) = rest.split_at(end);
            filled += self.learned.get(word).map_or(word, |real| real);
            let other = after.chars().next();
            filled.extend(other);
            rest = &after[other.map_or(0, char::len_utf8)..];
        }
        filled
    }

    fn compare(&mut self, name: &str, right: &Value, found: &Value) -> Result<(), String> {
        let wrong = || Err(format!("{name:?} should be {right}"));
        match (right, found) {
            (Value::Object(right), Value::Object(found)) => {
                if !right.keys().eq(found.keys()) {
                    return wrong();
                }
                let mut pairs = right.iter().zip(found.values());
                pairs.try_for_each(|((name, right), found)| self.compare(name, right, found))
            }
            (Value::Array(right), Value::Array(found)) if right.len() == found.len() => {
                let mut pairs = right.iter().zip(found);
                pairs.try_for_each(|(right, found)| self.compare(name, right, found))
            }
            (Value::Array(_) | Value::Object(_), _) => wrong(),
            _ if LEARNED.contains(&name) => {
                let text = |value: &Value| match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                let known = self
                    .learned
                    .entry(text(right))
                    .or_insert_with(|| text(found));
                // Every agent has other bytes, and the document has 0 for all.
                if *known == text(found) || name == "bytes" {
                    Ok(())
                } else {
                    wrong()
                }
            }
            _ if right == found => Ok(()),
            _ => wrong(),
        }
    }
}
