//! What goes back over HTTP.

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};

use hyper::body::{self, Bytes, Frame, SizeHint};
use hyper::header::{ALLOW, CACHE_CONTROL, CONTENT_TYPE, HeaderName, HeaderValue, RETRY_AFTER};
use hyper::{Response, StatusCode};
use tokio::sync::mpsc;

use crate::name::RequestName;
use crate::problem::{Code, Problem};

use super::room::Held;

pub(super) enum Body {
    /// None once it was handed on.
    Whole(Option<Bytes>),
    Events(mpsc::Receiver<Bytes>),
}

const JSON: &str = "application/json";
/// The one of Prometheus.
const METRICS: &str = "text/plain; version=0.0.4";
const EVENTS: &str = "text/event-stream";

impl body::Body for Body {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.get_mut() {
            Self::Whole(bytes) => Poll::Ready(bytes.take().map(|bytes| Ok(Frame::data(bytes)))),
            Self::Events(events) => {
                let next = events.poll_recv(context);
                next.map(|event| event.map(|event| Ok(Frame::data(event))))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(self, Self::Whole(None))
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Whole(bytes) => {
                let len = bytes.as_ref().map_or(0, Bytes::len);
                SizeHint::with_exact(len.try_into().expect("a length fits 64 bits"))
            }
            Self::Events(_) => SizeHint::default(),
        }
    }
}

fn response(status: StatusCode, kind: &'static str, body: Body) -> Response<Body> {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// What is ready to be written, and takes this room until then.
pub(super) fn bytes(bytes: Vec<u8>, held: Option<Held>) -> Bytes {
    match held {
        Some(held) => held.keep(bytes),
        None => bytes.into(),
    }
}

pub(super) fn json(status: StatusCode, json: Vec<u8>, held: Option<Held>) -> Response<Body> {
    response(status, JSON, Body::Whole(Some(bytes(json, held))))
}

pub(super) fn metrics(text: String) -> Response<Body> {
    response(StatusCode::OK, METRICS, Body::Whole(Some(text.into())))
}

pub(super) fn events(events: mpsc::Receiver<Bytes>) -> Response<Body> {
    response(StatusCode::OK, EVENTS, Body::Events(events))
}

pub(super) fn problem(problem: &Problem) -> Response<Body> {
    let status = StatusCode::from_u16(problem.code.status()).expect("our codes have real ones");
    let mut response = json(status, problem.to_json(), None);
    let headers = response.headers_mut();
    if let Some(seconds) = problem.code.retry_after() {
        headers.insert(RETRY_AFTER, seconds.into());
    }
    if problem.code == Code::NoKey {
        headers.insert(
            hyper::header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer"),
        );
    }
    response
}

/// Says under which id a change was asked for, so that it can be asked for again.
pub(super) fn with_id(mut response: Response<Body>, id: RequestName) -> Response<Body> {
    let id = HeaderValue::from_str(&id.to_string()).expect("a UUID is plain");
    let name = HeaderName::from_static("idempotency-key");
    response.headers_mut().insert(name, id);
    response
}

pub(super) fn with_methods(mut response: Response<Body>, methods: &str) -> Response<Body> {
    if let Ok(methods) = HeaderValue::from_str(methods) {
        response.headers_mut().insert(ALLOW, methods);
    }
    response
}
