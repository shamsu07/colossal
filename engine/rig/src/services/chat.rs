//! `OpenAI`'s older interface, Chat Completions, for an object that fits a schema.

use rand_chacha::ChaCha20Rng;
use serde_json::{Value, json};

use super::brain::example;
use super::json_answer;
use crate::Result;
use crate::protocol::Answer;

pub(crate) fn answer(request: &Value, open: usize, random: &mut ChaCha20Rng) -> Result<Answer> {
    let schema = &request["response_format"]["json_schema"]["schema"];
    let said = example(schema, schema, open, random).to_string();
    json_answer(&json!({
        "id": "chatcmpl_1", "object": "chat.completion", "created": 1_766_620_800, "model": request["model"],
        "choices": [{
            "index": 0, "finish_reason": "stop", "logprobs": null,
            "message": {"role": "assistant", "content": said, "refusal": null},
        }],
        "usage": {"prompt_tokens": 90, "completion_tokens": 77, "total_tokens": 167},
    }))
}
