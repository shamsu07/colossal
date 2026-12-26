//! What answers the calls: model providers, what strangers' agents use, and tools that make up a text.

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::Rng;
use serde_json::{Value, json};

use crate::Result;
use crate::protocol::{Answer, Call};

mod anthropic;
mod brain;
mod chat;
mod openai;
mod web;

use anthropic::Threads;

/// How the models steer a turn.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Plan {
    /// How many tools a model asks for at once.
    pub(crate) open: usize,
    /// After about this many calls, models stop asking for tools.
    pub(crate) calls: usize,
}

enum Provider {
    Anthropic,
    OpenAi,
    OpenAiChat,
}

#[derive(Debug)]
pub(crate) struct Services {
    plan: Plan,
    /// Providers refuse a request now and then, but not twice in a row, so that the SDKs' own retries
    /// are enough.
    refused: bool,
    /// Anthropic keeps a conversation for the next request, which then sends only what is new.
    threads: Threads,
}

impl Services {
    pub(crate) fn new(plan: Plan) -> Self {
        Self {
            plan,
            refused: false,
            threads: Threads::default(),
        }
    }

    pub(crate) fn answer(
        &mut self,
        call: &Call,
        number: usize,
        random: &mut ChaCha20Rng,
    ) -> Result<Answer> {
        let path = call
            .url
            .split_once("://")
            .map_or(&*call.url, |(_, path)| path);
        let provider = match path {
            "api.anthropic.com/v1/messages" | "api.anthropic.com/v1/messages?beta=true" => {
                Provider::Anthropic
            }
            "api.openai.com/v1/responses" => Provider::OpenAi,
            "api.openai.com/v1/chat/completions" => Provider::OpenAiChat,
            "api.firecrawl.dev/v1/search" => return web::search(true, random),
            "api.firecrawl.dev/v2/search" => return web::search(false, random),
            _ if path.starts_with("api.duffel.com/") => return web::flights(path, random),
            _ if path.starts_with("echo.example/") || path.starts_with("tool:echo/") => {
                return echo(call);
            }
            _ => return Ok(text(brain::words(200 + random.next_u32() % 4_000, random))),
        };
        if !self.refused && random.next_u32().is_multiple_of(16) {
            self.refused = true;
            return Ok(refusal(random));
        }
        self.refused = false;
        let request: Value = serde_json::from_str(&call.body)?;
        let tools = self.plan.calls.saturating_sub(number).min(self.plan.open);
        match provider {
            Provider::Anthropic => self.threads.answer(request, tools, random),
            Provider::OpenAi => openai::answer(&request, tools, self.plan.open, random),
            Provider::OpenAiChat => chat::answer(&request, self.plan.open, random),
        }
    }
}

/// The ways in which a provider fails that its SDK is meant to survive.
fn refusal(random: &mut ChaCha20Rng) -> Answer {
    let (status, headers) = match random.next_u32() % 4 {
        0 => {
            return Answer::Lost {
                error: "the connection was reset".into(),
                code: "failed",
            };
        }
        1 => (429, vec![("retry-after".into(), "2".into())]),
        2 => (500, vec![]),
        _ => (529, vec![]),
    };
    let body =
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}});
    Answer::Came {
        status,
        headers,
        body: body.to_string(),
    }
}

/// Sends the call back, for the adapter's tests.
fn echo(call: &Call) -> Result<Answer> {
    if call.url.ends_with("/lost") {
        return Ok(Answer::Lost {
            error: "nobody is there".into(),
            code: "failed",
        });
    }
    let Call {
        method,
        url,
        headers,
        body,
        bytes,
        ..
    } = call;
    let said =
        json!({"method": method, "url": url, "headers": headers, "body": body, "bytes": bytes});
    json_answer(&said)
}

fn text(body: String) -> Answer {
    answer(200, "text/plain", body)
}

#[expect(clippy::unnecessary_wraps, reason = "the callers return a `Result`")]
fn json_answer(value: &Value) -> Result<Answer> {
    Ok(answer(200, "application/json", value.to_string()))
}

fn answer(status: u16, kind: &str, body: String) -> Answer {
    Answer::Came {
        status,
        headers: vec![("content-type".into(), kind.into())],
        body,
    }
}

/// The events of a streamed answer, all at once: pieces go to people, and code gets the whole.
fn stream(events: &[Value]) -> Answer {
    let lines = events.iter().map(|event| {
        let kind = event["type"].as_str().unwrap_or_default();
        format!("event: {kind}\ndata: {event}\n\n")
    });
    answer(200, "text/event-stream", lines.collect())
}
