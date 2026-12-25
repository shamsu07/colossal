//! Making one call, and what it comes to.
//!
//! What is said here decides whether the call may be sent again. "Failed" is only for a request of
//! which surely nothing left, or that the provider turned away and that may be sent twice. Whenever
//! that isn't sure, the call is lost.

use std::io::Read;
use std::sync::Arc;

use colossal_core::{Attempt, CallName, Evidence, Millis, Money, Sending, Terms, Time};
use serde::{Deserialize, Serialize};
use ureq::Body;
use ureq::http::{self, HeaderMap};
use ureq::tls::TlsConfig;
use ureq::unversioned::resolver::Resolver;

use crate::answer::{Answer, Refusal, Response};
use crate::line::{Line, Lines, Patience, Route, Stop, is_forbidden};
use crate::price::Meter;
use crate::request::{Method, Request};
use crate::room::{Room, Share};
use crate::tool::Tool;

#[cfg(test)]
mod tests;

/// One attempt of a call, as its gateway gets it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub attempt: Attempt,
    pub tool: Tool,
    /// A [`Request`].
    #[serde(with = "serde_bytes")]
    pub request: Vec<u8>,
    pub terms: Terms,
    /// Without one, an answer costs the most that was set aside.
    pub meter: Option<Meter>,
    /// The request doesn't begin to leave after this.
    pub deadline: Time,
    pub patience: Patience,
}

/// A part of the body of an answer, on its way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    pub attempt: Attempt,
    /// The place of its first byte in the body.
    pub at: u64,
    #[serde(with = "serde_bytes")]
    pub bytes: Vec<u8>,
}

/// These ask to try again later: too many requests, no service, overloaded.
///
/// To a `once` call they are answers like any other. They don't prove that nothing was done: Envoy
/// and Heroku's router, among others, say 503 also when the server behind them broke off or took
/// too long. And as nobody tries such a call again, its code needs to know what the provider said.
const TURNED_AWAY: [u16; 3] = [429, 503, 529];

const KEY_AGAINST_DOUBLES: &str = "idempotency-key";

/// The first bytes of an answer, which don't count towards the memory that calls share.
const SHORT: usize = 256 << 10;
/// Enough for eight of the longest answers.
const SHARED: u64 = 64 << 20;

/// Makes the calls of one gateway, each on a thread of its own.
pub(crate) struct Caller {
    lines: Lines,
    room: Room,
}

impl Caller {
    pub(crate) fn new(names: Arc<dyn Resolver>, trust: TlsConfig) -> Self {
        Self {
            lines: Lines::new(names, trust),
            room: Room::new(SHARED),
        }
    }

    /// `tell` gets the pieces of a good answer's body as they come. An answer holds its share of the
    /// memory until what is returned with it is dropped.
    pub(crate) fn make(
        &self,
        call: &Call,
        stop: &Stop,
        tell: impl Fn(Piece),
    ) -> (Evidence, Option<Share<'_>>) {
        let request = match check(call) {
            Ok(request) => request,
            Err(refusal) => return (refused(refusal), None),
        };
        let Ok(head) = head(call, &request) else {
            return (refused(Refusal::Unreadable), None);
        };
        let route = Route {
            server: request.address.server(),
            network: call.tool.network,
            patience: call.patience,
        };
        let line = match call.terms.sending {
            // Of a connection that turns out dead, nobody can say whether the request arrived.
            Sending::Once => self.lines.open(route),
            Sending::Repeat | Sending::Keyed => self.lines.take(route),
        };
        if !stop.watch(&line) {
            return (never_left(), None);
        }
        let heard = match line.send(head, body(&request), call.deadline) {
            Ok(response) => self.hear(call, response, stop, tell),
            Err(error) => Err(unanswered(&error, &line)),
        };
        let goes_on = stop.let_go();
        match heard {
            Ok((response, share)) if goes_on => {
                self.lines.keep(line);
                (answered(call, response), Some(share))
            }
            // The end of an answer may be only that of the connection.
            Ok(_) => (Evidence::Lost, None),
            Err(evidence) => (evidence, None),
        }
    }

    /// Ends a call that another thread makes.
    pub(crate) fn stop(&self, stop: &Stop) {
        stop.stop();
        self.room.wake();
    }

    fn hear(
        &self,
        call: &Call,
        response: http::Response<Body>,
        stop: &Stop,
        tell: impl Fn(Piece),
    ) -> Result<(Response, Share<'_>), Evidence> {
        let (head, body) = response.into_parts();
        let status = head.status.as_u16();
        if call.terms.sending != Sending::Once && TURNED_AWAY.contains(&status) {
            return Err(Evidence::Failed {
                cost: Money::ZERO,
                pause: pause(&head.headers),
            });
        }
        let mut reader = body.into_reader();
        let mut buffer = [0; 16 << 10];
        let mut scrubber = call.tool.scrubber();
        let mut whole = Vec::new();
        let mut share = self.room.share();
        loop {
            let read = reader.read(&mut buffer).map_err(|_| Evidence::Lost)?;
            let bytes = match read {
                0 => scrubber.end(),
                read => scrubber.pass(&buffer[..read]),
            };
            let len = whole.len() + bytes.len();
            if length(len) > call.terms.room {
                return Err(too_long(call));
            }
            let more = length(len.saturating_sub(whole.len().max(SHORT)));
            if !share.grow(more, call.patience.silence, stop) {
                return Err(Evidence::Lost);
            }
            if head.status.is_success() && !bytes.is_empty() {
                tell(Piece {
                    attempt: call.attempt,
                    at: length(whole.len()),
                    bytes: bytes.clone(),
                });
            }
            whole.extend(bytes);
            if read == 0 {
                break;
            }
        }
        let response = Response {
            status,
            headers: headers(&call.tool, &head.headers),
            body: whole,
        };
        Ok((response, share))
    }
}

fn check(call: &Call) -> Result<Request, Refusal> {
    let request = Request::decode(&call.request).map_err(|_| Refusal::Unreadable)?;
    if !call.tool.address.covers(&request.address) {
        return Err(Refusal::NotCovered);
    }
    let takes_body = !matches!(request.method, Method::Get | Method::Head);
    if !takes_body && !request.body.is_empty() {
        return Err(Refusal::Body);
    }
    Ok(request)
}

/// The request's head as it goes out. It holds the key.
fn head(call: &Call, request: &Request) -> http::Result<http::Request<()>> {
    let mut head = http::Request::builder()
        .method(method(request.method))
        .uri(request.address.to_string());
    for (name, value) in request.headers.iter() {
        // The gateway's own counts, below.
        if call.terms.sending != Sending::Keyed || name != KEY_AGAINST_DOUBLES {
            head = head.header(name, &*call.tool.fill(name, value));
        }
    }
    if call.terms.sending == Sending::Keyed {
        head = head.header(KEY_AGAINST_DOUBLES, key_against_doubles(call.attempt.call));
    }
    head.body(())
}

/// Even an empty body has a length with these methods.
fn body(request: &Request) -> Option<&[u8]> {
    let has_length = match request.method {
        Method::Post | Method::Put | Method::Patch => true,
        Method::Get | Method::Head | Method::Options | Method::Delete => !request.body.is_empty(),
    };
    has_length.then_some(&request.body)
}

fn method(method: Method) -> http::Method {
    match method {
        Method::Get => http::Method::GET,
        Method::Head => http::Method::HEAD,
        Method::Options => http::Method::OPTIONS,
        Method::Delete => http::Method::DELETE,
        Method::Post => http::Method::POST,
        Method::Put => http::Method::PUT,
        Method::Patch => http::Method::PATCH,
    }
}

/// The same for each attempt of a call, and for no other call.
fn key_against_doubles(name: CallName) -> String {
    let CallName { agent, effect } = name;
    format!(
        "{:032x}-{}-{}-{}-{}",
        agent.id.0, agent.birth.0, effect.turn.0, effect.step.0, effect.place
    )
}

fn unanswered(error: &ureq::Error, line: &Line) -> Evidence {
    if is_forbidden(error) {
        refused(Refusal::Network)
    } else if line.has_left() {
        Evidence::Lost
    } else {
        never_left()
    }
}

pub(crate) fn never_left() -> Evidence {
    Evidence::Failed {
        cost: Money::ZERO,
        pause: Millis(0),
    }
}

/// An answer, since the same would happen each time.
fn refused(refusal: Refusal) -> Evidence {
    Evidence::Answered {
        answer: Answer::Refused(refusal).encode(),
        cost: Money::ZERO,
    }
}

/// The provider has done its work, and nobody read what it charges.
fn too_long(call: &Call) -> Evidence {
    Evidence::Answered {
        answer: Answer::TooLong.encode(),
        cost: call.terms.worst,
    }
}

fn answered(call: &Call, response: Response) -> Evidence {
    let cost = call.meter.and_then(|meter| meter.cost(&response));
    let cost = cost.unwrap_or(call.terms.worst);
    let mut answer = Answer::Response(response).encode();
    if length(answer.len()) > call.terms.room {
        answer = Answer::TooLong.encode();
    }
    Evidence::Answered { answer, cost }
}

/// How long the provider wants to be left alone.
fn pause(headers: &HeaderMap) -> Millis {
    let seconds = headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok());
    let seconds = seconds.and_then(|value| value.parse::<u64>().ok());
    Millis(seconds.unwrap_or(0).saturating_mul(1_000))
}

fn headers(tool: &Tool, headers: &HeaderMap) -> Vec<(String, String)> {
    let text = |bytes: &[u8]| tool.scrub(bytes).into_iter().map(char::from).collect();
    let headers = headers.iter();
    headers
        .map(|(name, value)| (text(name.as_str().as_bytes()), text(value.as_bytes())))
        .collect()
}

fn length(bytes: usize) -> u64 {
    u64::try_from(bytes).unwrap_or(u64::MAX)
}
