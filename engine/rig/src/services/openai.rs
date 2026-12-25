//! `OpenAI`'s Responses, whole or streamed.

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::Rng;
use serde_json::{Value, json};

use super::brain::{Tool, ask_for, example, words};
use super::{json_answer, stream};
use crate::Result;
use crate::protocol::Answer;

pub(crate) fn answer(
    request: &Value,
    tools: usize,
    open: usize,
    random: &mut ChaCha20Rng,
) -> Result<Answer> {
    let offered: Vec<Tool<'_>> = request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            Some(Tool {
                name: tool["name"].as_str()?,
                input: &tool["parameters"],
            })
        })
        .collect();
    let format = &request["text"]["format"]["schema"];
    let uses = ask_for(&offered, tools, random);
    let said = if format.is_object() && uses.is_empty() {
        example(format, format, open, random).to_string()
    } else {
        words(300, random).trim().to_owned()
    };
    let mut id = |kind: &str| format!("{kind}_{:016x}", random.next_u64());
    let mut output = vec![json!({
        "type": "message", "id": id("msg"), "role": "assistant", "status": "completed",
        "content": [{"type": "output_text", "text": said, "annotations": []}],
    })];
    for (name, input) in uses {
        output.push(json!({
            "type": "function_call", "id": id("fc"), "call_id": id("call"), "name": name,
            "arguments": input.to_string(), "status": "completed",
        }));
    }
    let response = json!({
        "id": id("resp"), "object": "response", "created_at": 1_766_620_800, "status": "completed",
        "model": request["model"], "error": null, "incomplete_details": null, "instructions": null,
        "metadata": {}, "tools": [], "tool_choice": "auto", "parallel_tool_calls": true,
        "temperature": 1, "top_p": 1, "output": output,
        "usage": {
            "input_tokens": random.next_u32() % 9_000, "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": 77, "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": 100,
        },
    });
    if request["stream"] != true {
        return json_answer(&response);
    }
    Ok(stream(&events(&response, &output)))
}

fn events(response: &Value, output: &[Value]) -> Vec<Value> {
    let mut started = response.clone();
    started["status"] = "in_progress".into();
    started["output"] = json!([]);
    let mut events = vec![json!({"type": "response.created", "response": started})];
    for (index, item) in output.iter().enumerate() {
        events.push(json!({
            "type": "response.output_item.added", "output_index": index, "item": item,
        }));
        if let Some(text) = item["content"][0]["text"].as_str() {
            for piece in text.as_bytes().chunks(40).map(String::from_utf8_lossy) {
                events.push(json!({
                    "type": "response.output_text.delta", "item_id": item["id"],
                    "output_index": index, "content_index": 0, "delta": piece,
                }));
            }
        }
        events.push(json!({
            "type": "response.output_item.done", "output_index": index, "item": item,
        }));
    }
    events.push(json!({"type": "response.completed", "response": response}));
    for (number, event) in events.iter_mut().enumerate() {
        event["sequence_number"] = number.into();
    }
    events
}
