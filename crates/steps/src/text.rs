//! What the engine reads of a run, as `engine/README.md` describes it.
//!
//! A turn that runs again is told its past in these words, and a program may do anything with them.
//! So a text must never change for something that a log may already hold, the words of errors
//! included. `text/examples.txt` has every one of them.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use colossal_core::{
    Body, Event, Input, Message, Name, Origin, Outcome, Period, Recipient, Run, Start,
};
use colossal_gateway::Answer;
use colossal_worker::{Tag, Turn, Wait};
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};

use crate::names::id;

#[cfg(test)]
mod tests;

/// Nobody has as much. The core takes what was spent from a limit that is none, too.
const NO_LIMIT: u64 = u64::MAX / 2;

#[derive(Serialize)]
struct Handed<'a> {
    left: Left,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn: Option<Beginning<'a>>,
    #[serde(flatten)]
    event: Told<'a>,
}

#[derive(Clone, Copy, Serialize)]
struct Left {
    #[serde(skip_serializing_if = "Option::is_none")]
    money: Option<u64>,
    bytes: u64,
    time: u64,
}

#[derive(Serialize)]
struct Beginning<'a> {
    number: u64,
    agent: String,
    version: u64,
    values: BTreeMap<&'a str, Cow<'a, RawValue>>,
    lists: BTreeMap<&'a str, u64>,
    complete: bool,
    waits: Vec<Wait>,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Told<'a> {
    Message(Said<'a>),
    Returned { to: Cow<'a, str> },
    Call(End<'a>),
    Ask(End<'a>),
    Receive(End<'a>),
    Timer(End<'a>),
}

#[derive(Serialize)]
struct End<'a> {
    tag: Tag,
    #[serde(flatten)]
    how: How<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum How<'a> {
    Answered {
        status: u16,
        headers: Vec<(String, String)>,
        #[serde(flatten)]
        content: Content,
    },
    Said(Said<'a>),
    Fired {},
    Lost {
        error: String,
        code: Code,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Content {
    Body(String),
    Bytes(String),
}

#[derive(Serialize)]
struct Said<'a> {
    /// None for a person, of whom the kernel knows nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<Sender<'a>>,
    #[serde(flatten)]
    what: What<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Sender<'a> {
    /// The same text for the same person or program outside.
    Outside {
        caller: String,
    },
    Agent {
        agent: String,
    },
    Helper {
        agent: String,
        helper: &'a str,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum What<'a> {
    Body(Cow<'a, RawValue>),
    Failed(u64),
}

/// Why a wait ended with nothing, for programs.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
enum Code {
    Failed,
    Unknown,
    TimedOut,
    NoMoney,
    Refused,
    TooLarge,
    Unreadable,
}

/// The run as a worker takes it. An error means that the state is damaged.
pub(crate) fn turn(run: &Run) -> io::Result<Turn> {
    let past = run.past.iter();
    let past = past.map(|(past, digest)| Ok((input(past)?, *digest)));
    Ok(Turn {
        past: past.collect::<io::Result<_>>()?,
        next: input(&run.next)?,
    })
}

fn input(input: &Input) -> io::Result<colossal_worker::Input> {
    let left = input.given.left;
    let left = Left {
        money: (left.money.0 < NO_LIMIT).then_some(left.money.0),
        bytes: left.bytes,
        time: left.time.0,
    };
    let start = input.start.as_ref();
    let mut turn = start.map(|start| beginning(input, start)).transpose()?;
    // A turn begins with one event, whatever else is waiting.
    let most = if start.is_some() {
        1
    } else {
        input.events.len()
    };
    let events = input.events.iter().take(most).map(|event| {
        let handed = Handed {
            left,
            turn: turn.take(),
            event: told(event)?,
        };
        Ok(serde_json::to_string(&handed)?)
    });
    Ok(colossal_worker::Input {
        time: input.given.time,
        seed: input.given.seed,
        events: events.collect::<io::Result<_>>()?,
    })
}

fn beginning<'a>(input: &Input, start: &'a Start) -> io::Result<Beginning<'a>> {
    let values = start.values.first.iter();
    let lists = start.lists.first.iter();
    let mut waits = Vec::new();
    for waiting in &input.given.waits {
        let wait = wait(&waiting.tag)?;
        // Whoever waited for a number is gone.
        if let Tag::Name(_) = wait.tag() {
            waits.push(wait);
        }
    }
    Ok(Beginning {
        number: input.turn.0,
        agent: id(input.agent.id),
        version: input.given.code.0,
        values: values
            .map(|(name, value)| (&*name.0, json(value)))
            .collect(),
        lists: lists.map(|(name, len)| (&*name.0, *len)).collect(),
        complete: start.values.complete && start.lists.complete,
        waits,
    })
}

fn told(event: &Event) -> io::Result<Told<'_>> {
    Ok(match event {
        Event::Message(message) => Told::Message(said(message)),
        Event::Returned { to } => Told::Returned {
            to: match to {
                Recipient::Agent(agent) => id(*agent).into(),
                Recipient::Helper(name) => (&*name.0).into(),
            },
        },
        Event::Resolved { tag, outcome, .. } => {
            let wait = wait(tag)?;
            let how = how(&wait, outcome)?;
            match wait {
                Wait::Call(tag) => Told::Call(End { tag, how }),
                Wait::Ask(tag) => Told::Ask(End { tag, how }),
                Wait::Receive(tag) => Told::Receive(End { tag, how }),
                Wait::Timer(tag) => Told::Timer(End { tag, how }),
            }
        }
    })
}

fn how<'a>(wait: &Wait, outcome: &'a Outcome) -> io::Result<How<'a>> {
    Ok(match outcome {
        Outcome::Answered(bytes) => match wait {
            Wait::Call(_) => answered(bytes),
            Wait::Ask(_) => How::Said(Said {
                from: None,
                what: What::Body(json(bytes)),
            }),
            Wait::Receive(_) | Wait::Timer(_) => {
                return Err(damaged("an answer to what nobody asked"));
            }
        },
        Outcome::Received(message) => How::Said(said(message)),
        Outcome::Fired => How::Fired {},
        Outcome::TooLarge => too_large(),
        Outcome::Failed => lost(Code::Failed, "it did not happen"),
        Outcome::NoMoney(short) => lost(
            Code::NoMoney,
            format!(
                "it could cost more than {} has left {}",
                short.level,
                match short.period {
                    Period::Day => "for this day",
                    Period::Month => "for this month",
                    Period::All => "in all",
                }
            ),
        ),
        Outcome::Refused(why) => lost(Code::Refused, why.to_string()),
        Outcome::TimedOut => lost(Code::TimedOut, "nothing came before the deadline"),
        Outcome::Unknown => lost(
            Code::Unknown,
            "it went out, and nobody knows what became of it",
        ),
    })
}

/// What the gateway wrote down for whoever made the call.
fn answered(bytes: &[u8]) -> How<'static> {
    let response = match Answer::decode(bytes) {
        Ok(Answer::Response(response)) => response,
        Ok(Answer::TooLong) => return too_large(),
        Ok(Answer::Refused(why)) => return lost(Code::Refused, why.to_string()),
        Err(unreadable) => return lost(Code::Unreadable, unreadable.to_string()),
    };
    How::Answered {
        status: response.status,
        headers: response.headers,
        content: match String::from_utf8(response.body) {
            Ok(text) => Content::Body(text),
            Err(error) => Content::Bytes(BASE64_STANDARD.encode(error.as_bytes())),
        },
    }
}

fn too_large() -> How<'static> {
    lost(Code::TooLarge, "the answer is larger than its room")
}

fn lost(code: Code, error: impl Into<String>) -> How<'static> {
    let error = error.into();
    How::Lost { error, code }
}

fn said(message: &Message) -> Said<'_> {
    let from = match &message.from {
        Origin::Outside(caller, _) => Sender::Outside {
            caller: format!("{}-{}", caller.home, caller.number.0),
        },
        Origin::Agent(agent) => Sender::Agent {
            agent: id(agent.id),
        },
        Origin::Helper(agent, name) => Sender::Helper {
            agent: id(agent.id),
            helper: &name.0,
        },
    };
    let what = match &message.body {
        Body::Text(bytes) => What::Body(json(bytes)),
        Body::HelperFailed(turn) => What::Failed(turn.0),
    };
    let from = Some(from);
    Said { from, what }
}

fn wait(tag: &Name) -> io::Result<Wait> {
    Wait::of(tag).ok_or_else(|| damaged("a wait that no program can have asked for"))
}

pub(crate) fn damaged(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// JSON as it is, and anything else as a string.
fn json(bytes: &[u8]) -> Cow<'_, RawValue> {
    if let Ok(json) = serde_json::from_slice(bytes) {
        return Cow::Borrowed(json);
    }
    let text = String::from_utf8_lossy(bytes);
    Cow::Owned(to_raw_value(&text).expect("a string can be written"))
}
