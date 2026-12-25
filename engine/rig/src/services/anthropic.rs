//! Anthropic's Messages, whole or streamed.

use std::collections::BTreeMap;

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::Rng;
use serde_json::{Value, json};

use super::brain::{Tool, ask_for, example, words};
use super::{json_answer, stream};
use crate::Result;
use crate::protocol::Answer;

/// The tools of each conversation that is held here, by the id of its last answer. Each can go on once.
#[derive(Debug, Default)]
pub(crate) struct Threads(BTreeMap<String, Value>);

impl Threads {
    pub(crate) fn answer(
        &mut self,
        mut request: Value,
        tools: usize,
        random: &mut ChaCha20Rng,
    ) -> Result<Answer> {
        let is_held = request["thread"].is_object();
        if let Some(last) = request["thread"]["previous_message_id"].as_str() {
            let known = self.0.remove(last);
            // A thread may end at any time. The SDK then sends the whole conversation again.
            let Some(known) = known.filter(|_| !random.next_u32().is_multiple_of(8)) else {
                let details = json!({"error_code": "thread_not_found"});
                let error =
                    json!({"type": "not_found_error", "message": "gone", "details": details});
                let body = json!({"type": "error", "error": error}).to_string();
                return Ok(super::answer(404, "application/json", body));
            };
            request["tools"] = known;
        }
        let id = format!("msg_{:016x}", random.next_u64());
        let answer = answer(&request, &id, tools, random);
        if is_held {
            self.0.insert(id, request["tools"].take());
        }
        answer
    }
}

fn answer(request: &Value, id: &str, tools: usize, random: &mut ChaCha20Rng) -> Result<Answer> {
    let offered: Vec<Tool<'_>> = request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            Some(Tool {
                name: tool["name"].as_str()?,
                input: &tool["input_schema"],
            })
        })
        .collect();
    let forced = request["tool_choice"]["name"].as_str();
    let format = &request["output_config"]["format"]["schema"];
    let mut content = Vec::new();
    let uses = if let Some(name) = forced {
        let tool = offered.into_iter().find(|tool| tool.name == name);
        ask_for(&[tool.ok_or("the forced tool isn't offered")?], 1, random)
    } else {
        ask_for(&offered, tools, random)
    };
    if format.is_object() && uses.is_empty() {
        content
            .push(json!({"type": "text", "text": example(format, format, 3, random).to_string()}));
    } else {
        content.push(json!({"type": "text", "text": words(300, random).trim()}));
    }
    let stop = if uses.is_empty() {
        "end_turn"
    } else {
        "tool_use"
    };
    for (name, input) in uses {
        let id = format!("toolu_{:016x}", random.next_u64());
        content.push(json!({"type": "tool_use", "id": id, "name": name, "input": input}));
    }
    let mut message = json!({
        "id": id, "type": "message", "role": "assistant",
        "model": request["model"], "content": content, "stop_reason": stop, "stop_sequence": null,
        "usage": {
            "input_tokens": random.next_u32() % 9_000, "output_tokens": random.next_u32() % 900,
            "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0,
        },
    });
    if request["stream"] != true {
        return json_answer(&message);
    }
    message["content"] = json!([]);
    message["stop_reason"] = Value::Null;
    Ok(stream(&events(&message, &content, stop)))
}

fn events(message: &Value, content: &[Value], stop: &str) -> Vec<Value> {
    let mut events = vec![json!({"type": "message_start", "message": message})];
    for (index, block) in content.iter().enumerate() {
        let mut empty = block.clone();
        let whole = if block["type"] == "text" {
            empty["text"] = "".into();
            block["text"].as_str().unwrap_or_default().to_owned()
        } else {
            empty["input"] = json!({});
            block["input"].to_string()
        };
        events.push(json!({"type": "content_block_start", "index": index, "content_block": empty}));
        for piece in whole.as_bytes().chunks(40).map(String::from_utf8_lossy) {
            let delta = if block["type"] == "text" {
                json!({"type": "text_delta", "text": piece})
            } else {
                json!({"type": "input_json_delta", "partial_json": piece})
            };
            events.push(json!({"type": "content_block_delta", "index": index, "delta": delta}));
        }
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    events.push(json!({
        "type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null},
        "usage": {"output_tokens": 77},
    }));
    events.push(json!({"type": "message_stop"}));
    events
}
