//! What an answer says that its request took.

use serde_json::Value;

use super::{Format, Tokens};
use crate::answer::Response;

/// None if the answer doesn't say it, or not at the usual prices.
pub(super) fn tokens(format: Format, response: &Response) -> Option<Tokens> {
    let kind = response.header("content-type").unwrap_or_default();
    let mut said = Said::default();
    if kind.starts_with("text/event-stream") {
        for line in response.body.split(|byte| *byte == b'\n') {
            if let Some(event) = line.strip_prefix(b"data:")
                && let Ok(event) = serde_json::from_slice(event)
            {
                said.hear(format, &event);
            }
        }
    } else {
        said.hear(format, &serde_json::from_slice(&response.body).ok()?);
        said.is_over = true;
    }
    said.tokens(format)
}

/// What an answer has said so far. Later counts take the place of earlier ones.
#[derive(Default)]
struct Said {
    usage: serde_json::Map<String, Value>,
    /// Whether these are the last counts. A stream first tells some that still grow.
    is_over: bool,
    is_unusual: bool,
}

impl Said {
    fn hear(&mut self, format: Format, event: &Value) {
        let kind = event["type"].as_str().unwrap_or_default();
        // The answer itself is inside of some events.
        let (answer, is_last) = match format {
            Format::Messages if kind == "message_start" => (&event["message"], false),
            Format::Messages => (event, kind == "message_delta"),
            Format::Responses if event["response"].is_object() => (&event["response"], true),
            Format::ChatCompletions | Format::Responses => (event, true),
        };
        if let Some(usage) = answer["usage"].as_object() {
            self.is_over |= is_last;
            let tier = answer["service_tier"].as_str();
            self.is_unusual |= !matches!(tier, None | Some("default"));
            for (name, value) in usage {
                if !value.is_null() {
                    self.usage.insert(name.clone(), value.clone());
                }
            }
        }
    }

    fn tokens(&self, format: Format) -> Option<Tokens> {
        if !self.is_over || self.is_unusual {
            return None;
        }
        match format {
            Format::Messages => self.messages(),
            Format::ChatCompletions => self.parts(
                "prompt_tokens",
                "prompt_tokens_details",
                "completion_tokens",
            ),
            Format::Responses => {
                self.parts("input_tokens", "input_tokens_details", "output_tokens")
            }
        }
    }

    fn count(&self, name: &str) -> Option<u64> {
        self.usage.get(name)?.as_u64()
    }

    /// Anthropic counts what was read from a cache and written to it apart from the rest.
    fn messages(&self) -> Option<Tokens> {
        let is = |name: &str, usual: &[&str]| {
            let value = self.usage.get(name).and_then(Value::as_str);
            value.is_none_or(|value| usual.contains(&value))
        };
        let searches = self.usage.get("server_tool_use");
        let searches = searches.and_then(|tools| tools["web_search_requests"].as_u64());
        let rounds = self.usage.get("iterations").and_then(Value::as_array);
        if !is("service_tier", &["standard"])
            || !is("speed", &["standard"])
            || !is("inference_geo", &["global", "not_available"])
            || searches.is_some_and(|searches| searches > 0)
            || rounds.is_some_and(|rounds| rounds.len() > 1)
        {
            return None;
        }
        let written = self.count("cache_creation_input_tokens").unwrap_or(0);
        let lasting = self.usage.get("cache_creation");
        let lasting = lasting.and_then(|kinds| kinds["ephemeral_1h_input_tokens"].as_u64());
        let long_cache_write = lasting.unwrap_or(0);
        Some(Tokens {
            input: self.count("input_tokens")?,
            cache_read: self.count("cache_read_input_tokens").unwrap_or(0),
            cache_write: written.checked_sub(long_cache_write)?,
            long_cache_write,
            output: self.count("output_tokens")?,
        })
    }

    /// `OpenAI` counts them as part of the whole.
    fn parts(&self, whole: &str, details: &str, output: &str) -> Option<Tokens> {
        let details = self.usage.get(details).unwrap_or(&Value::Null);
        let count = |name: &str| details[name].as_u64().unwrap_or(0);
        let lasting = &details["cache_write_tokens_details"]["ttl_12h_tokens"];
        let long_cache_write = lasting.as_u64().unwrap_or(0);
        let (cache_read, written) = (count("cached_tokens"), count("cache_write_tokens"));
        let input = self.count(whole)?.checked_sub(cache_read)?;
        Some(Tokens {
            input: input.checked_sub(written)?,
            cache_read,
            cache_write: written.checked_sub(long_cache_write)?,
            long_cache_write,
            output: self.count(output)?,
        })
    }
}
