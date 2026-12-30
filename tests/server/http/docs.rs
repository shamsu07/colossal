//! The examples in `docs/http.md`, played one after the other.
//!
//! Ids, numbers of records and times are others each time. Each is learned where it first stands, and
//! has to be the same wherever the document has it again.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::script;
use super::town::Town;
use crate::Test;
use crate::client::{Client, wait_until};
use crate::machines::Machines;

pub(crate) const TESTS: &[Test] = tests![the_examples_in_the_documentation_are_true,];

const DOCS: &str = include_str!("../../../docs/http.md");

/// The fields whose values are others each time.
const LEARNED: [&str; 12] = [
    "bytes", "call", "goes", "id", "key", "person", "question", "record", "sha256", "since",
    "until", "version",
];

/// Where the tool of the document is.
const BOOKINGS: &str = "https://bookings.example/v1/";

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

fn the_examples_in_the_documentation_are_true() {
    let mut town = Town::on(Machines::start(3));
    let cluster = lose_a_machine(&mut town);
    town.put_tool("claude", &town.providers.model(), "repeat");
    let mut reader = Reader::default();
    let mut wrong = Vec::new();
    let docs = DOCS.replace(BOOKINGS, &town.providers.bookings());
    for example in docs.split("```http\n").skip(1) {
        let mut example = Example::read(example.split("\n```").next().unwrap());
        if example.path == "/v1/cluster" {
            example.answer = cluster.to_string();
        }
        if let Err(error) = reader.play(&town, &example) {
            wrong.push(format!("{} {}: {error}", example.method, example.path));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

/// Goes to the machine that leads, and ends one of the others. Returns what the document would have to
/// say of them.
fn lose_a_machine(town: &mut Town) -> Value {
    let example = DOCS.split("GET /v1/cluster\n\n200\n").nth(1).unwrap();
    let example: Value = serde_json::from_str(example.split("\n```").next().unwrap()).unwrap();
    let cluster = town.client().get("/v1/cluster").expect(200);
    let machines = cluster["machines"].as_array().unwrap();
    let leads = machines
        .iter()
        .position(|machine| machine["role"] == "leads");
    let leads = leads.unwrap();
    let away = (leads + 1) % 3;
    let id = |index: usize| u16::try_from(index + 1).unwrap();
    town.address = town.machines.door(id(leads));
    town.machines.kill(id(away));
    let mut client = town.client();
    let role = |cluster: &Value, index: usize| cluster["machines"][index]["role"].clone();
    wait_until(|| role(&client.get("/v1/cluster").expect(200), away) == "away");
    let mut right = Vec::new();
    for (index, machine) in machines.iter().enumerate() {
        // In the document the first leads and the last is away.
        let like = [leads, 3 - leads - away, away]
            .iter()
            .position(|it| *it == index);
        let mut like = example["machines"][like.unwrap()].clone();
        for name in ["machine", "address"] {
            like[name] = machine[name].clone();
        }
        right.push(like);
    }
    json!({ "machines": right })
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
        let (path, mut body) = (self.fill(&example.path), self.fill(&example.body));
        if body.starts_with("agent(") {
            // The engine that is made up runs no JavaScript. As a rule it never applies, and only makes
            // this program another than the one before.
            body = format!("{}{body}\t\t\n", script::program(&town.providers));
        }
        let headers: Vec<&str> = example.headers.iter().map(|header| &**header).collect();
        if path == "/v1/stuck" {
            // The document doesn't say how long an agent takes to get there.
            wait_until(|| client.get(&path).expect(200)["items"] != json!([]));
        }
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
            drop(town.providers.next_call());
        }
        Ok(())
    }

    /// The model says what the events in the document have.
    fn watch(&mut self, town: &Town, client: &mut Client, events: &str) -> Result<(), String> {
        let mut call = None;
        for event in events.split("\n\n") {
            let (name, data) = event.split_once('\n').unwrap();
            let right: Value = serde_json::from_str(data.trim_start_matches("data: ")).unwrap();
            if let Some(text) = right["text"].as_str() {
                let next = || town.providers.next_call();
                call.get_or_insert_with(next).say(text);
            } else if let Some(reply) = right["reply"].as_str()
                && let Some(call) = call.take()
            {
                call.answer(reply);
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
                if right.len() != found.len() {
                    return wrong();
                }
                right.iter().try_for_each(|(name, right)| {
                    let found = found
                        .get(name)
                        .ok_or_else(|| format!("{name:?} is missing"))?;
                    self.compare(name, right, found)
                })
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
