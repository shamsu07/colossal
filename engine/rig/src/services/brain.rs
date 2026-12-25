//! What a made-up model thinks: which tools to ask for, and what to say.

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::Rng;
use serde_json::{Map, Value};

const WORDS: &str = "the of and to in is that for it as was with be by on not he his but at are this have \
    from or had an they which one you were her all she there would their we him been has when who will more \
    no if out so said what up its about into than them can only other new some could time these two may then \
    do first any my now such like our over man me even most made after also did many before must through";

pub(crate) fn words(bytes: u32, random: &mut ChaCha20Rng) -> String {
    let words: Vec<&str> = WORDS.split_whitespace().collect();
    let mut text = String::new();
    while text.len() < bytes as usize {
        text += pick(&words, random);
        text.push(' ');
    }
    text
}

fn pick<'a, T>(items: &'a [T], random: &mut ChaCha20Rng) -> &'a T {
    let index = random.next_u64() % (items.len() as u64);
    &items[usize::try_from(index).expect("it is less than a length")]
}

/// A tool that the request offers, whatever its provider calls the parts.
#[derive(Debug)]
pub(crate) struct Tool<'a> {
    pub(crate) name: &'a str,
    pub(crate) input: &'a Value,
}

/// Picks `count` tools and makes up their inputs.
pub(crate) fn ask_for<'a>(
    tools: &[Tool<'a>],
    count: usize,
    random: &mut ChaCha20Rng,
) -> Vec<(&'a str, Value)> {
    if tools.is_empty() {
        return Vec::new();
    }
    (0..count)
        .map(|_| {
            let tool = pick(tools, random);
            (tool.name, example(tool.input, tool.input, random))
        })
        .collect()
}

/// Makes up a value that the JSON schema allows, as far as frameworks' schemas go. `root` is what its
/// references start from.
pub(crate) fn example(schema: &Value, root: &Value, random: &mut ChaCha20Rng) -> Value {
    if let Some(value) = schema.get("const") {
        return value.clone();
    }
    if let Some(values) = schema["enum"].as_array() {
        return pick(values, random).clone();
    }
    if let Some(name) = schema["$ref"].as_str() {
        let target = root.pointer(name.trim_start_matches('#'));
        return example(target.unwrap_or(&Value::Null), root, random);
    }
    if let Some(choices) = schema["anyOf"].as_array() {
        return example(pick(choices, random), root, random);
    }
    let kind = match &schema["type"] {
        Value::Array(kinds) => kinds[0].as_str(),
        kind => kind.as_str(),
    };
    match kind {
        Some("object") => {
            let properties = schema["properties"].as_object().into_iter().flatten();
            let values = properties.map(|(name, part)| (name.clone(), example(part, root, random)));
            Value::Object(values.collect::<Map<_, _>>())
        }
        Some("array") => {
            let least = schema["minItems"].as_u64().unwrap_or(1);
            let most = schema["maxItems"].as_u64().unwrap_or(least + 2).max(least);
            let count = least + random.next_u64() % (most - least + 1);
            (0..count)
                .map(|_| example(&schema["items"], root, random))
                .collect()
        }
        Some("number" | "integer") => {
            let least = schema["minimum"].as_u64().unwrap_or(1);
            let most = schema["maximum"]
                .as_u64()
                .unwrap_or(least + 9)
                .clamp(least, least + 1_000);
            (least + random.next_u64() % (most - least + 1)).into()
        }
        Some("boolean") => random.next_u32().is_multiple_of(2).into(),
        Some("null") => Value::Null,
        _ => words(24, random).trim().into(),
    }
}
