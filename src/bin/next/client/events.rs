//! What a cluster tells as it happens, in the text of server-sent events.

use std::io::{self, BufRead, BufReader, Read};

use colossal_door::view;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::refusal::Wrong as Problem;
use crate::failure::Failure;

/// The longest line. A reply has a megabyte at most, and each byte of it can take six in JSON.
const LINE: u64 = 8 << 20;

pub(crate) struct Events<R> {
    lines: BufReader<R>,
}

#[derive(Debug)]
pub(crate) enum Event {
    /// How the request stands.
    Request(view::Request),
    Speech(Speech),
    /// Nobody will say more, whoever is asked.
    Error(Failure),
}

/// What models say while someone waits.
#[derive(Debug)]
pub(crate) enum Speech {
    Words(Words),
    /// Some are missing here.
    Missed,
}

/// What a model says.
#[derive(Debug, Deserialize)]
pub(crate) struct Words {
    /// The turn, the step, and the place in the step.
    pub(crate) call: String,
    /// How often the call was sent. With a higher one, what it said before counts no more.
    pub(crate) attempt: u32,
    pub(crate) text: String,
}

impl<R: Read> Events<R> {
    pub(crate) fn new(stream: R) -> Self {
        let lines = BufReader::new(stream);
        Self { lines }
    }

    /// Waits for the next one. None at the end, which can come at any time.
    pub(crate) fn next(&mut self) -> io::Result<Option<Event>> {
        let (mut name, mut data) = (String::new(), String::new());
        loop {
            let mut line = String::new();
            if self.lines.by_ref().take(LINE).read_line(&mut line)? == 0 {
                return Ok(None);
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(found) = line.strip_prefix("event: ") {
                found.clone_into(&mut name);
            } else if let Some(found) = line.strip_prefix("data: ") {
                data += found;
            } else if line.is_empty() && !data.is_empty() {
                match &*name {
                    "request" => return Ok(Some(Event::Request(json(&data)?))),
                    "text" => return Ok(Some(Event::Speech(Speech::Words(json(&data)?)))),
                    "missed" => return Ok(Some(Event::Speech(Speech::Missed))),
                    "error" => return Ok(json::<Problem>(&data)?.last().map(Event::Error)),
                    // What it doesn't need, or what only a newer program knows.
                    _ => {
                        name.clear();
                        data.clear();
                    }
                }
            }
        }
    }
}

fn json<T: DeserializeOwned>(data: &str) -> io::Result<T> {
    Ok(serde_json::from_str(data)?)
}
