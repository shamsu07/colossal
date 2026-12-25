//! The most tokens that a request can take.
//!
//! No text has more tokens than bytes. Everything else that a request can ask for is either known
//! here, or makes the most unknown.

use std::fmt;

use serde::de::{Error, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use super::{Format, Model, Tokens, Unknown, shorten};

/// What providers add of their own, such as what explains tools to the model: 804 tokens at most by
/// Anthropic's pages.
const ADDED: u64 = 1_000;
/// What a tool adds that the provider describes to the model by itself: up to 7,550 tokens.
const TOOL: u64 = 8_000;

/// Fields that cost nothing but their own tokens. What isn't here may bring in text that is stored
/// elsewhere, start other models or have another price.
const MESSAGES: &[&str] = &[
    "cache_control",
    "max_tokens",
    "messages",
    "metadata",
    "model",
    "output_config",
    "stop_sequences",
    "stream",
    "system",
    "temperature",
    "thinking",
    "tool_choice",
    "tools",
    "top_k",
    "top_p",
];
const CHAT_COMPLETIONS: &[&str] = &[
    "frequency_penalty",
    "function_call",
    "functions",
    "logit_bias",
    "logprobs",
    "max_completion_tokens",
    "max_tokens",
    "messages",
    "metadata",
    "model",
    "n",
    "parallel_tool_calls",
    "presence_penalty",
    "prompt_cache_key",
    "prompt_cache_options",
    "prompt_cache_retention",
    "reasoning_effort",
    "response_format",
    "safety_identifier",
    "seed",
    "stop",
    "store",
    "stream",
    "stream_options",
    "temperature",
    "tool_choice",
    "tools",
    "top_logprobs",
    "top_p",
    "user",
    "verbosity",
];
const RESPONSES: &[&str] = &[
    "include",
    "input",
    "instructions",
    "max_output_tokens",
    "max_tool_calls",
    "metadata",
    "model",
    "parallel_tool_calls",
    "prompt_cache_key",
    "prompt_cache_options",
    "prompt_cache_retention",
    "reasoning",
    "safety_identifier",
    "store",
    "stream",
    "stream_options",
    "temperature",
    "text",
    "tool_choice",
    "tools",
    "top_logprobs",
    "top_p",
    "truncation",
    "user",
];

/// Fields with a price of their own, and the values that leave it as it is.
const USUAL: &[(&str, &[&str])] = &[
    ("inference_geo", &["global"]),
    ("service_tier", &["auto", "default", "standard_only"]),
    ("speed", &["standard"]),
];

/// The start of the names of Anthropic's tools that run at the caller's.
const CLIENT_TOOLS: [&str; 5] = [
    "bash_",
    "browser_toolset_",
    "computer_",
    "memory_",
    "text_editor_",
];

/// The body of a request.
pub(super) struct Fields {
    fields: Map<String, Value>,
    bytes: u64,
}

impl Fields {
    /// None if it isn't an object, or has a field twice anywhere, since another reader may take the
    /// other.
    pub(super) fn read(body: &[u8]) -> Option<Self> {
        let Unique(Value::Object(fields)) = serde_json::from_slice(body).ok()? else {
            return None;
        };
        let bytes = u64::try_from(body.len()).ok()?;
        Some(Self { fields, bytes })
    }

    /// As providers do, takes `null` for no field.
    fn get(&self, name: &str) -> Option<&Value> {
        self.fields.get(name).filter(|value| !value.is_null())
    }

    pub(super) fn text(&self, name: &str) -> Option<&str> {
        self.get(name)?.as_str()
    }

    fn list(&self, name: &str) -> Result<&[Value], Unknown> {
        list(self.get(name).unwrap_or(&Value::Null), name)
    }

    /// `false` says that something isn't wanted, and is as good as nothing.
    fn check_names(&self, harmless: &[&str]) -> Result<(), Unknown> {
        for (name, value) in &self.fields {
            let usual = USUAL.iter().find(|(other, _)| other == name);
            let is_usual = usual.is_some_and(|(_, usual)| {
                let value = value.as_str().unwrap_or_default();
                usual.contains(&value)
            });
            let is_harmless = harmless.contains(&&**name) || is_usual;
            if !is_harmless && !value.is_null() && *value != Value::Bool(false) {
                return Err(uses(name));
            }
        }
        Ok(())
    }

    fn limit(&self, name: &str) -> Result<Option<u64>, Unknown> {
        match self.get(name) {
            Some(value) => value.as_u64().map(Some).ok_or_else(|| uses(name)),
            None => Ok(None),
        }
    }
}

pub(super) fn tokens(format: Format, fields: &Fields, model: &Model) -> Result<Tokens, Unknown> {
    let (added, images, output) = match format {
        Format::Messages => messages(fields)?,
        Format::ChatCompletions => chat_completions(fields)?,
        Format::Responses => responses(fields)?,
    };
    let images = match (images, model.image) {
        (0, _) => 0,
        (count, Some(most)) => most.saturating_mul(count),
        (_, None) => return Err(uses("image")),
    };
    let input = [ADDED, added, images]
        .into_iter()
        .fold(fields.bytes, u64::saturating_add);
    let (answers, limit) = output;
    let limit = limit.or(model.longest_output).ok_or(Unknown::NoLimit)?;
    let mut tokens = Tokens {
        output: limit.saturating_mul(answers),
        ..Tokens::default()
    };
    // Writing to a cache is the dearest that can happen to a token of a request.
    if fields.fields.values().any(lasts_for_hours) {
        tokens.long_cache_write = input;
    } else {
        tokens.cache_write = input;
    }
    Ok(tokens)
}

/// What a request takes beside its text: more tokens, images, and how many answers with how many
/// tokens each, if it sets a limit.
type Extras = (u64, u64, (u64, Option<u64>));

fn messages(fields: &Fields) -> Result<Extras, Unknown> {
    fields.check_names(MESSAGES)?;
    let mut added = 0;
    for tool in fields.list("tools")? {
        let kind = text(tool, "type").unwrap_or("custom");
        if CLIENT_TOOLS.iter().any(|known| kind.starts_with(known)) {
            added += TOOL;
        } else if kind != "custom" {
            return Err(uses(kind));
        }
    }
    let mut images = 0;
    for message in fields.list("messages")? {
        images += blocks(&message["content"])?;
    }
    images += blocks(fields.get("system").unwrap_or(&Value::Null))?;
    let limit = fields.limit("max_tokens")?;
    // The answer may then be as long as the model's window.
    let thinking = fields.get("thinking");
    let thinking = thinking.and_then(|thinking| thinking["budget_tokens"].as_u64());
    if thinking > limit {
        return Err(uses("budget_tokens"));
    }
    Ok((added, images, (1, limit)))
}

/// Counts the images in what someone said to Claude.
fn blocks(content: &Value) -> Result<u64, Unknown> {
    let mut images = 0;
    for block in list(content, "content")? {
        let source = text(&block["source"], "type").unwrap_or_default();
        match (text(block, "type").unwrap_or_default(), source) {
            ("text" | "tool_use" | "thinking" | "redacted_thinking", _) | ("document", "text") => {}
            ("tool_result", _) => images += blocks(&block["content"])?,
            ("document", "content") => images += blocks(&block["source"]["content"])?,
            ("image", "base64") => images += 1,
            (kind, _) => return Err(uses(kind)),
        }
    }
    Ok(images)
}

fn chat_completions(fields: &Fields) -> Result<Extras, Unknown> {
    fields.check_names(CHAT_COMPLETIONS)?;
    check_tools(fields)?;
    let mut images = 0;
    for message in fields.list("messages")? {
        if !message["audio"].is_null() {
            return Err(uses("audio"));
        }
        images += parts(&message["content"])?;
    }
    let limits = [
        fields.limit("max_completion_tokens")?,
        fields.limit("max_tokens")?,
    ];
    let answers = fields.limit("n")?.unwrap_or(1).max(1);
    Ok((0, images, (answers, limits.into_iter().flatten().max())))
}

fn responses(fields: &Fields) -> Result<Extras, Unknown> {
    fields.check_names(RESPONSES)?;
    check_tools(fields)?;
    let mut images = 0;
    for item in fields.list("input")? {
        images += match text(item, "type").unwrap_or("message") {
            "message" => parts(&item["content"])?,
            "function_call_output" | "custom_tool_call_output" => parts(&item["output"])?,
            "function_call" | "custom_tool_call" | "reasoning" => 0,
            kind => return Err(uses(kind)),
        };
    }
    Ok((0, images, (1, fields.limit("max_output_tokens")?)))
}

fn check_tools(fields: &Fields) -> Result<(), Unknown> {
    let kinds = fields.list("tools")?.iter().map(|tool| text(tool, "type"));
    match kinds
        .map(Option::unwrap_or_default)
        .find(|kind| !matches!(*kind, "function" | "custom"))
    {
        Some(kind) => Err(uses(kind)),
        None => Ok(()),
    }
}

/// Counts the images in what someone said to one of `OpenAI`'s models.
fn parts(content: &Value) -> Result<u64, Unknown> {
    let mut images = 0;
    for part in list(content, "content")? {
        let kind = text(part, "type").unwrap_or_default();
        let image = &part["image_url"];
        let image = image.as_str().or_else(|| image["url"].as_str());
        match (kind, image) {
            ("text" | "refusal" | "input_text" | "output_text", _) => {}
            ("image_url" | "input_image", Some(image)) if image.starts_with("data:") => images += 1,
            (kind, _) => return Err(uses(kind)),
        }
    }
    Ok(images)
}

/// Whether it asks for the longer of the two lives that a cache can have, wherever that is said.
fn lasts_for_hours(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(lasts_for_hours),
        Value::Object(fields) => {
            let ttl = fields.get("ttl").and_then(Value::as_str);
            matches!(ttl, Some("1h" | "12h")) || fields.values().any(lasts_for_hours)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

/// A text alone stands for a list with nothing else in it.
fn list<'a>(value: &'a Value, name: &str) -> Result<&'a [Value], Unknown> {
    match value {
        Value::Null | Value::String(_) => Ok(&[]),
        Value::Array(items) => Ok(items),
        Value::Bool(_) | Value::Number(_) | Value::Object(_) => Err(uses(name)),
    }
}

fn text<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name)?.as_str()
}

fn uses(what: &str) -> Unknown {
    Unknown::Uses(shorten(what))
}

/// A value in which no object has a field twice, at any depth.
struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Reader).map(Self)
    }
}

struct Reader;

impl<'de> Visitor<'de> for Reader {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a value whose objects have each field once")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(Unique(value)) = list.next_element()? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields = Map::new();
        while let Some((name, Unique(value))) = map.next_entry()? {
            if fields.insert(name, value).is_some() {
                return Err(A::Error::custom("a field that comes twice"));
            }
        }
        Ok(Value::Object(fields))
    }
}
