//! What a program reads of its agent's state while it runs.

use std::io;

use colossal_core::{AgentRef, Name, Rows, StepNumber, items, list_length, value};
use serde::Deserialize;

#[cfg(test)]
mod tests;

/// What the engine asks for, as `engine/README.md` describes it.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Read {
    Value(Name),
    Length(Name),
    List { name: Name, from: u64, to: u64 },
}

/// State as it was when the turn began. The program itself knows what the turn wrote.
pub(crate) fn read(rows: &dyn Rows, agent: AgentRef, what: &str) -> io::Result<Option<String>> {
    // Whoever asks for something else took the worker over, and has only itself to fool.
    let Ok(what) = serde_json::from_str(what) else {
        return Ok(None);
    };
    let begun = StepNumber(1);
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    Ok(match what {
        Read::Value(name) => value(rows, agent, &name, begun)?.map(text),
        Read::Length(name) => Some(list_length(rows, agent, &name, begun)?.to_string()),
        Read::List { name, from, to } => {
            let items = items(rows, agent, &name, from..to, begun)?;
            let items: Vec<String> = items.into_iter().map(text).collect();
            Some(format!("[{}]", items.join(",")))
        }
    })
}
