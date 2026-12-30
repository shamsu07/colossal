//! A made-up model, so that a first try needs no key and costs nothing. It speaks Anthropic's Messages on
//! this computer, and only `colossal dev` starts it. No server knows of it: to them it is a tool like any
//! other.

use std::io::{self, BufRead as _, BufReader, Error, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

/// The longest request, and the longest line above it.
const REQUEST: usize = 32 << 20;
const LINE: u64 = 64 << 10;
/// Between two words, so that someone sees them come.
const PAUSE: Duration = Duration::from_millis(30);
/// It repeats no more than this of what it was told.
const REPEATED: usize = 200;

#[derive(Deserialize)]
struct Request {
    model: String,
    #[serde(default)]
    stream: bool,
    messages: Vec<Message>,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    content: Value,
}

/// Answers for as long as this program runs. Returns where.
pub(super) fn start() -> io::Result<SocketAddr> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let address = listener.local_addr()?;
    thread::spawn(move || {
        for connection in listener.incoming().flatten() {
            thread::spawn(move || answer(&connection));
        }
    });
    Ok(address)
}

fn answer(mut connection: &TcpStream) -> io::Result<()> {
    let body = read(connection)?;
    let request: Request = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => {
            let error = json!({"type": "invalid_request_error", "message": error.to_string()});
            let body = json!({"type": "error", "error": error}).to_string();
            let head = head("400 Bad Request", "application/json", body.len());
            return connection.write_all((head + &body).as_bytes());
        }
    };
    let words = words(&request);
    if !request.stream {
        let body = message(&request.model, &words.concat()).to_string();
        let head = head("200 OK", "application/json", body.len());
        return connection.write_all((head + &body).as_bytes());
    }
    let events = events(&request.model, &words);
    let length = events.iter().map(String::len).sum();
    connection.write_all(head("200 OK", "text/event-stream", length).as_bytes())?;
    for event in events {
        connection.write_all(event.as_bytes())?;
        thread::sleep(PAUSE);
    }
    Ok(())
}

/// The body of a request.
fn read(connection: &TcpStream) -> io::Result<Vec<u8>> {
    let mut connection = BufReader::new(connection);
    let mut length = 0;
    loop {
        let mut line = String::new();
        connection.by_ref().take(LINE).read_line(&mut line)?;
        let Some((name, value)) = line.split_once(':') else {
            if line.trim().is_empty() {
                break;
            }
            // The first line.
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().map_err(Error::other)?;
        }
    }
    if length > REQUEST {
        return Err(Error::other("the request is too long"));
    }
    let mut body = vec![0; length];
    connection.read_exact(&mut body)?;
    Ok(body)
}

fn head(status: &str, kind: &str, length: usize) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n"
    )
}

/// What it says, in the pieces in which it comes.
fn words(request: &Request) -> Vec<String> {
    let mut messages = request.messages.iter().rev();
    let last = messages.find(|message| message.role == "user");
    let last = last
        .map(|message| text(&message.content))
        .unwrap_or_default();
    let heard = if last.is_empty() {
        "You said nothing that I can read.".to_owned()
    } else {
        format!("You said: \"{last}\"")
    };
    let text = format!(
        "I am a made-up model, and cost nothing. {heard} With ANTHROPIC_API_KEY in the environment, a real \
         one answers."
    );
    text.split_inclusive(' ').map(str::to_owned).collect()
}

/// The texts of a message, which has others beside them, such as what tools brought.
fn text(content: &Value) -> String {
    let text = match content {
        Value::Array(blocks) => {
            let texts = blocks.iter().filter_map(|block| block["text"].as_str());
            texts.collect::<Vec<_>>().join(" ")
        }
        content => content.as_str().unwrap_or_default().to_owned(),
    };
    let short: String = text.chars().take(REPEATED).collect();
    if short.len() < text.len() {
        short + "…"
    } else {
        short
    }
}

fn message(model: &str, text: &str) -> Value {
    json!({
        "id": "msg_made_up", "type": "message", "role": "assistant", "model": model,
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 0, "output_tokens": 0},
    })
}

fn events(model: &str, words: &[String]) -> Vec<String> {
    let mut start = message(model, "");
    start["content"] = json!([]);
    start["stop_reason"] = Value::Null;
    let block = json!({"type": "text", "text": ""});
    let mut events = vec![
        json!({"type": "message_start", "message": start}),
        json!({"type": "content_block_start", "index": 0, "content_block": block}),
    ];
    events.extend(words.iter().map(|word| {
        let delta = json!({"type": "text_delta", "text": word});
        json!({"type": "content_block_delta", "index": 0, "delta": delta})
    }));
    let end = json!({"stop_reason": "end_turn", "stop_sequence": null});
    events.extend([
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": end, "usage": {"output_tokens": 0}}),
        json!({"type": "message_stop"}),
    ]);
    let events = events.iter().map(|event| {
        let kind = event["type"].as_str().unwrap_or_default();
        format!("event: {kind}\ndata: {event}\n\n")
    });
    events.collect()
}
