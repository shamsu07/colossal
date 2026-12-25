//! The frames between a node and a worker: the length of the body, a kind and the body. Both sides
//! refuse a frame over its kind's limit before they make room for it.
//!
//! The node sends a task, and the worker answers it once. In between the worker may ask for state
//! and wait for it, so there is never more than one request on its way.

use std::io;

use colossal_core::{Digest, Seed, Time, limits};

use crate::image::MOST_MEMORY;
use crate::turn::{Input, Turn};

/// A turn with all its events, or the scripts of a program.
pub(crate) const MAX_REQUEST: usize = 64 << 20;
/// What a step came to: 8 MB of effects, as JSON.
pub(crate) const MAX_OUTCOME: usize = 16 << 20;
/// All that a program may begin with, and where its parts go.
pub(crate) const MAX_START: usize = MOST_MEMORY + (1 << 20);
/// A name of 256 bytes, as JSON.
const MAX_QUESTION: usize = 4 << 10;
/// What a step may log. A worker leaves out the rest.
pub(crate) const LOG_ROOM: usize = 64 << 10;
/// What a line takes up of it. Empty ones aren't free.
pub(crate) fn log_cost(line: &str) -> usize {
    16 + line.len()
}

pub(crate) const MAX_REASON: usize = 8 << 10;

const HEAD: usize = 5;

/// What a node sends.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Run(Turn),
    /// Runs these scripts in an engine that has run none, and wants the memory they leave.
    Load(Vec<String>),
    /// The answer to [`Reply::Read`].
    State(Option<String>),
}

/// What a worker sends.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// It is locked down, and has read nothing yet.
    Ready,
    Read(String),
    Log(String),
    /// What each event of the next step came to.
    Ran(Vec<String>),
    /// This step of the turn came to something else than before.
    Diverged {
        step: usize,
        outcomes: Vec<String>,
    },
    Loaded(Vec<u8>),
    /// The engine gave up, for this reason.
    Broke(String),
}

/// What a worker was asked for, which decides what it may send. A node could otherwise be made to
/// hold a whole start for each worker that runs a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Awaited {
    Ready,
    Run,
    Load,
}

const RUN: u8 = 0;
const LOAD: u8 = 1;
const STATE: u8 = 2;
const NO_STATE: u8 = 3;

const READY: u8 = 0;
const READ: u8 = 1;
const LOG: u8 = 2;
const RAN: u8 = 3;
const DIVERGED: u8 = 4;
const LOADED: u8 = 5;
const BROKE: u8 = 6;

impl Turn {
    /// At least what its frame takes: beside its texts, an input has a time, a seed and a digest.
    pub(crate) fn size(&self) -> usize {
        let past = self.past.iter().map(|(input, _)| input);
        let inputs = past.chain([&self.next]);
        inputs.map(|input| 72 + texts_size(&input.events)).sum()
    }
}

/// At least what a frame with these texts and a number or two takes.
pub(crate) fn texts_size(texts: &[String]) -> usize {
    16 + texts.iter().map(|text| 4 + text.len()).sum::<usize>()
}

pub(crate) fn encode_run(turn: &Turn) -> Vec<u8> {
    frame(RUN, |body| {
        put_length(body, turn.past.len());
        for (input, digest) in &turn.past {
            put_input(body, input);
            body.extend(digest.0);
        }
        put_input(body, &turn.next);
    })
}

pub(crate) fn encode_load(scripts: &[String]) -> Vec<u8> {
    frame(LOAD, |body| put_texts(body, scripts))
}

pub(crate) fn encode_state(state: Option<&str>) -> Vec<u8> {
    match state {
        Some(state) => frame(STATE, |body| body.extend(state.as_bytes())),
        None => frame(NO_STATE, |_| ()),
    }
}

impl Request {
    pub(crate) fn decode(kind: u8, body: &[u8]) -> io::Result<Self> {
        let mut body = Reader(body);
        let request = match kind {
            RUN => {
                let count = body.length()?;
                let mut past = Vec::new();
                for _ in 0..count {
                    past.push((body.input()?, Digest(body.array()?)));
                }
                let next = body.input()?;
                Self::Run(Turn { past, next })
            }
            LOAD => Self::Load(body.texts(MAX_REQUEST)?),
            STATE => Self::State(Some(body.rest_text()?)),
            NO_STATE => Self::State(None),
            _ => return Err(invalid("an unknown kind of request")),
        };
        body.end()?;
        Ok(request)
    }
}

impl Reply {
    pub(crate) fn encode(&self) -> Vec<u8> {
        match self {
            Self::Ready => frame(READY, |_| ()),
            Self::Read(what) => frame(READ, |body| body.extend(what.as_bytes())),
            Self::Log(line) => frame(LOG, |body| body.extend(line.as_bytes())),
            Self::Ran(outcomes) => frame(RAN, |body| put_texts(body, outcomes)),
            Self::Diverged { step, outcomes } => frame(DIVERGED, |body| {
                put_length(body, *step);
                put_texts(body, outcomes);
            }),
            Self::Loaded(start) => frame(LOADED, |body| body.extend(start)),
            Self::Broke(reason) => frame(BROKE, |body| body.extend(reason.as_bytes())),
        }
    }

    /// Reads the first frame of what a worker has sent, once all of it is there, and says how long
    /// it is.
    pub(crate) fn first(received: &[u8], awaited: Awaited) -> io::Result<Option<(Self, usize)>> {
        let Some((head, rest)) = received.split_first_chunk() else {
            return Ok(None);
        };
        let (kind, len) = read_head(*head, |kind| Self::most(kind, awaited))?;
        let Some(body) = rest.get(..len) else {
            return Ok(None);
        };
        Ok(Some((Self::decode(kind, body)?, HEAD + len)))
    }

    fn decode(kind: u8, body: &[u8]) -> io::Result<Self> {
        let mut body = Reader(body);
        let reply = match kind {
            READY => Self::Ready,
            READ => Self::Read(body.rest_text()?),
            LOG => Self::Log(body.rest_text()?),
            RAN => Self::Ran(body.texts(limits::EVENTS_IN_STEP)?),
            DIVERGED => Self::Diverged {
                step: body.length()?,
                outcomes: body.texts(limits::EVENTS_IN_STEP)?,
            },
            LOADED => Self::Loaded(body.rest().to_vec()),
            BROKE => Self::Broke(body.rest_text()?),
            _ => return Err(invalid("an unknown kind of reply")),
        };
        body.end()?;
        Ok(reply)
    }

    fn most(kind: u8, awaited: Awaited) -> usize {
        match (awaited, kind) {
            (Awaited::Run | Awaited::Load, READ) => MAX_QUESTION,
            (Awaited::Run | Awaited::Load, LOG) => LOG_ROOM,
            (Awaited::Run | Awaited::Load, BROKE) => MAX_REASON,
            (Awaited::Run, RAN | DIVERGED) => MAX_OUTCOME,
            (Awaited::Load, LOADED) => MAX_START,
            _ => 0,
        }
    }
}

/// The kind and the length of a frame that begins like this.
fn read_head(head: [u8; HEAD], most: impl Fn(u8) -> usize) -> io::Result<(u8, usize)> {
    let [a, b, c, d, kind] = head;
    let len = Reader(&[a, b, c, d]).length()?;
    if len > most(kind) {
        return Err(invalid("a frame over its limit"));
    }
    Ok((kind, len))
}

/// Reads one request with `read`, which fills what it is given or says that there is no more.
pub(crate) fn receive(
    mut read: impl FnMut(&mut [u8]) -> io::Result<bool>,
) -> io::Result<Option<Request>> {
    let mut head = [0; HEAD];
    if !read(&mut head)? {
        return Ok(None);
    }
    let (kind, len) = read_head(head, |_| MAX_REQUEST)?;
    let mut body = vec![0; len];
    if !read(&mut body)? {
        return Ok(None);
    }
    Request::decode(kind, &body).map(Some)
}

fn frame(kind: u8, put_body: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut frame = vec![0; HEAD - 1];
    frame.push(kind);
    put_body(&mut frame);
    let len = length(frame.len() - HEAD).to_le_bytes();
    frame[..len.len()].copy_from_slice(&len);
    frame
}

fn length(len: usize) -> u32 {
    u32::try_from(len).expect("what is sent was held against its limit")
}

fn put_length(body: &mut Vec<u8>, len: usize) {
    body.extend(length(len).to_le_bytes());
}

fn put_texts(body: &mut Vec<u8>, texts: &[String]) {
    put_length(body, texts.len());
    for text in texts {
        put_length(body, text.len());
        body.extend(text.as_bytes());
    }
}

fn put_input(body: &mut Vec<u8>, input: &Input) {
    body.extend(input.time.0.to_le_bytes());
    body.extend(input.seed.0);
    put_texts(body, &input.events);
}

/// Takes apart what came from a process or a file that may lie.
pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> io::Result<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(len).ok_or_else(ends_early)?;
        self.0 = rest;
        Ok(bytes)
    }

    fn array<const LEN: usize>(&mut self) -> io::Result<[u8; LEN]> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or_else(ends_early)?;
        self.0 = rest;
        Ok(*bytes)
    }

    pub(crate) fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub(crate) fn length(&mut self) -> io::Result<usize> {
        usize::try_from(self.u32()?).map_err(io::Error::other)
    }

    /// Empty texts take many times the room of their frame, so there may be only so many.
    fn texts(&mut self, most: usize) -> io::Result<Vec<String>> {
        let count = self.length()?;
        if count > most {
            return Err(invalid("a list with too many texts"));
        }
        let mut texts = Vec::new();
        for _ in 0..count {
            let len = self.length()?;
            texts.push(text(self.bytes(len)?)?);
        }
        Ok(texts)
    }

    fn input(&mut self) -> io::Result<Input> {
        Ok(Input {
            time: Time(u64::from_le_bytes(self.array()?)),
            seed: Seed(self.array()?),
            events: self.texts(MAX_REQUEST)?,
        })
    }

    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }

    fn rest_text(&mut self) -> io::Result<String> {
        text(self.rest())
    }

    fn end(&self) -> io::Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(invalid("a frame with something behind its end"))
        }
    }
}

fn text(bytes: &[u8]) -> io::Result<String> {
    String::from_utf8(bytes.to_vec()).map_err(|_| invalid("a text that isn't UTF-8"))
}

fn ends_early() -> io::Error {
    invalid("something that ends too early")
}

pub(crate) fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(event: &str) -> Input {
        Input {
            time: Time(7),
            seed: Seed([3; 32]),
            events: vec![event.to_owned(), String::new()],
        }
    }

    #[test]
    fn a_request_arrives_as_it_was_sent() {
        let turn = Turn {
            past: vec![(input("one"), Digest([1; 32]))],
            next: input("two"),
        };
        let scripts = vec!["a".to_owned(), "b".to_owned()];
        let requests = [
            (encode_run(&turn), Request::Run(turn)),
            (encode_load(&scripts), Request::Load(scripts)),
            (encode_state(None), Request::State(None)),
            (encode_state(Some("")), Request::State(Some(String::new()))),
        ];
        for (sent, request) in requests {
            let mut rest = &sent[..];
            let received = receive(|room| {
                let (bytes, after) = rest.split_at(room.len());
                room.copy_from_slice(bytes);
                rest = after;
                Ok(true)
            });
            assert_eq!(received.unwrap(), Some(request));
        }
    }

    #[test]
    fn a_reply_arrives_whole_or_not_yet() {
        let replies = [
            (Awaited::Ready, Reply::Ready),
            (Awaited::Run, Reply::Read("name".to_owned())),
            (Awaited::Load, Reply::Log(String::new())),
            (Awaited::Run, Reply::Ran(vec!["x".to_owned()])),
            (
                Awaited::Run,
                Reply::Diverged {
                    step: 2,
                    outcomes: vec!["y".to_owned()],
                },
            ),
            (Awaited::Load, Reply::Loaded(vec![0xff])),
            (Awaited::Load, Reply::Broke("why".to_owned())),
        ];
        let mut received = Vec::new();
        for (awaited, reply) in replies {
            let sent = reply.encode();
            received.extend(&sent[..sent.len() - 1]);
            assert_eq!(Reply::first(&received, awaited).unwrap(), None);
            received.extend(&sent[sent.len() - 1..]);
            // What comes behind it is left alone.
            received.push(0xff);
            let first = Reply::first(&received, awaited).unwrap();
            assert_eq!(first, Some((reply, sent.len())));
            received.clear();
        }
    }

    #[test]
    fn a_reply_over_its_limit_is_refused_by_its_first_bytes() {
        for awaited in [Awaited::Ready, Awaited::Run, Awaited::Load] {
            for kind in 0..=u8::MAX {
                let len = length(Reply::most(kind, awaited) + 1).to_le_bytes();
                let head = [&len[..], &[kind]].concat();
                assert!(Reply::first(&head, awaited).is_err());
            }
        }
    }

    #[test]
    fn a_worker_may_send_much_only_if_it_was_asked_for_it() {
        let start = Reply::Loaded(vec![0]).encode();
        assert!(Reply::first(&start, Awaited::Load).is_ok());
        assert!(Reply::first(&start, Awaited::Run).is_err());
        let outcome = Reply::Ran(Vec::new()).encode();
        assert!(Reply::first(&outcome, Awaited::Load).is_err());
        let log = Reply::Log("x".to_owned()).encode();
        assert!(Reply::first(&log, Awaited::Ready).is_err());
    }

    #[test]
    fn a_reply_that_lies_about_its_lengths_is_refused() {
        let mut more_texts = Reply::Ran(vec!["x".to_owned()]).encode();
        more_texts[HEAD] = 2;
        let mut longer_text = Reply::Ran(vec!["x".to_owned()]).encode();
        longer_text[HEAD + 4] = 2;
        let mut fewer_texts = Reply::Ran(vec!["x".to_owned()]).encode();
        fewer_texts[HEAD] = 0;
        let mut no_text = Reply::Log("x".to_owned()).encode();
        no_text[HEAD] = 0xff;
        let many_texts = Reply::Ran(vec![String::new(); limits::EVENTS_IN_STEP + 1]).encode();
        for reply in [more_texts, longer_text, fewer_texts, no_text, many_texts] {
            assert!(Reply::first(&reply, Awaited::Run).is_err());
        }
    }
}
