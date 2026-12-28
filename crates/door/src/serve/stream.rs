//! What someone hears who watches a request or an agent, as an event stream.
//!
//! - `request` or `agent`: how it stands now. The last one of a request says how it was settled.
//! - `text`: what a model says, as it comes. `raw` is the same of a provider that writes in a way
//!   that the door doesn't know.
//! - `again`: the call is sent once more, so what came of it before doesn't count.
//! - `missed`: something is lost to this reader, who was too slow or came later.
//! - `error`: the last of a stream that can't go on.

use std::collections::BTreeMap;
use std::sync::Arc;

use colossal_core::{Attempt, EffectId};
use hyper::body::Bytes;
use serde::Serialize;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout_at};

use crate::answer::{Answer, Json, Live, Speech};
use crate::view;

use super::limits;
use super::node::{Asked, Next};
use super::response::bytes;
use super::room::{Held, Room};
use super::speech::Reader;

/// So many calls are heard at once. For one more, the one that was made first is forgotten.
const CALLS: usize = 64;

/// What is watched.
#[derive(Clone, Copy, Debug)]
pub(super) enum Subject {
    Request,
    Agent,
}

#[derive(Serialize)]
struct Heard<'a> {
    /// The turn, the step and the place in it, which are the same in all attempts.
    call: String,
    /// So that someone whose connection broke sees whether the call has started over meanwhile.
    attempt: u32,
    tool: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<&'a str>,
}

/// The calls whose answers come, each with the number of its last attempt.
struct Calls {
    readers: BTreeMap<EffectId, (u32, Reader)>,
    room: Arc<Room>,
}

/// Writes events until the last answer, or until the reader is gone.
pub(super) async fn tell(
    (first, mut held): (Json, Option<Held>),
    mut asked: Asked,
    on: Subject,
    reader: mpsc::Sender<Bytes>,
) {
    let mut calls = Calls::new(asked.room());
    let mut events = event(on.word(), &first.0);
    let mut is_over = false;
    let mut beat = Instant::now();
    loop {
        let events_and_room = bytes(std::mem::take(&mut events), held.take());
        if !events_and_room.is_empty() {
            if reader.send(events_and_room).await.is_err() {
                return;
            }
            beat = Instant::now() + limits::BEAT;
        }
        if is_over {
            return;
        }
        let next = tokio::select! {
            () = reader.closed() => return,
            next = timeout_at(beat, asked.next()) => next,
        };
        let Ok(next) = next else {
            // A comment.
            events.extend(b":\n\n");
            continue;
        };
        if asked.has_missed() {
            events.extend(event("missed", b"{}"));
        }
        let more = match next {
            Next::Live(live, room) => {
                held = Some(room);
                match live {
                    Live::Agent(json) => event(on.word(), &json.0),
                    piece @ Live::Piece { .. } => calls.hear(&piece),
                }
            }
            Next::Answer(said) => {
                is_over = true;
                held = said.held;
                match said.answer {
                    Answer::Found(json) | Answer::Open(json) => event(on.word(), &json.0),
                    Answer::Problem(problem) => event("error", &problem.to_json()),
                    Answer::Added(_) | Answer::Text(_) => Vec::new(),
                }
            }
        };
        events.extend(more);
    }
}

impl Calls {
    fn new(room: Arc<Room>) -> Self {
        Self {
            readers: BTreeMap::new(),
            room,
        }
    }

    fn hear(&mut self, piece: &Live) -> Vec<u8> {
        let Live::Piece {
            attempt,
            tool,
            speech,
            at,
            bytes,
        } = piece
        else {
            return Vec::new();
        };
        let Attempt { call, number } = attempt;
        let heard = |text| {
            let effect = call.effect;
            view::json(&Heard {
                call: format!("{}.{}.{}", effect.turn.0, effect.step.0, effect.place),
                attempt: *number,
                tool: &tool.0,
                text,
            })
        };
        let mut events = Vec::new();
        let new = || (*number, Reader::new(*speech, self.room.clone()));
        let (last, reader) = self.readers.entry(call.effect).or_insert_with(new);
        if *last > *number {
            return events;
        }
        if *last < *number {
            events.extend(event("again", &heard(None)));
            (*last, *reader) = new();
        }
        let said = reader.hear(*at, bytes);
        if said.missed {
            events.extend(event("missed", b"{}"));
        }
        if !said.text.is_empty() {
            events.extend(event(speech.word(), &heard(Some(&said.text))));
        }
        if self.readers.len() > CALLS {
            self.readers.pop_first();
        }
        events
    }
}

impl Subject {
    fn word(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Agent => "agent",
        }
    }
}

impl Speech {
    fn word(self) -> &'static str {
        match self {
            Self::Messages | Self::ChatCompletions | Self::Responses => "text",
            Self::Other => "raw",
        }
    }
}

/// `data` is JSON, which has line breaks only between its parts. There a space means the same, and
/// a line break would end the event's data.
fn event(kind: &str, data: &[u8]) -> Vec<u8> {
    let mut event = format!("event: {kind}\ndata: ").into_bytes();
    let is_break = |byte: &u8| matches!(byte, b'\n' | b'\r');
    event.extend(
        data.iter()
            .map(|byte| if is_break(byte) { b' ' } else { *byte }),
    );
    event.extend(b"\n\n");
    event
}

#[cfg(test)]
mod tests {
    use colossal_core::{AgentId, AgentRef, CallName, RecordNumber, StepNumber, TurnNumber};

    use super::*;

    fn piece(place: u16, number: u32, at: u64, bytes: &[u8]) -> Live {
        let agent = AgentRef {
            id: AgentId(1),
            birth: RecordNumber(2),
        };
        let effect = EffectId {
            turn: TurnNumber(3),
            step: StepNumber(4),
            place,
        };
        Live::Piece {
            attempt: Attempt {
                call: CallName { agent, effect },
                number,
            },
            tool: "crm".into(),
            speech: Speech::Other,
            at,
            bytes: bytes.to_vec(),
        }
    }

    fn hear(calls: &mut Calls, piece: &Live) -> String {
        String::from_utf8(calls.hear(piece)).unwrap()
    }

    #[test]
    fn a_reader_hears_that_a_call_is_sent_again() {
        let mut calls = Calls::new(Room::new(1 << 20));
        let first = hear(&mut calls, &piece(0, 1, 0, b"on"));
        let data = r#"{"call":"3.4.0","attempt":1,"tool":"crm","text":"on"}"#;
        assert_eq!(first, format!("event: raw\ndata: {data}\n\n"));
        let second = hear(&mut calls, &piece(0, 2, 0, b"one"));
        let data = r#"{"call":"3.4.0","attempt":2,"tool":"crm"}"#;
        let again = format!("event: again\ndata: {data}\n\n");
        assert!(
            second.starts_with(&again) && second.contains("\"one\""),
            "{second}"
        );
        // Late word of the first attempt.
        assert_eq!(hear(&mut calls, &piece(0, 1, 2, b"e")), "");
        assert!(hear(&mut calls, &piece(1, 1, 0, b"two")).contains("3.4.1"));
    }

    #[test]
    fn a_reader_hears_that_something_is_missing() {
        let mut calls = Calls::new(Room::new(1 << 20));
        hear(&mut calls, &piece(0, 1, 0, b"one"));
        let after_a_gap = hear(&mut calls, &piece(0, 1, 5, b"three"));
        assert!(
            after_a_gap.starts_with("event: missed\ndata: {}\n\n"),
            "{after_a_gap}"
        );
        assert!(!hear(&mut calls, &piece(0, 1, 10, b"four")).contains("missed"));
    }

    #[test]
    fn a_reader_of_many_calls_remembers_the_latest() {
        let mut calls = Calls::new(Room::new(1 << 20));
        for place in 0..1_000 {
            hear(&mut calls, &piece(place, 1, 0, b"x"));
            assert!(calls.readers.len() <= CALLS);
        }
        assert!(!hear(&mut calls, &piece(999, 1, 1, b"y")).contains("missed"));
    }
}
