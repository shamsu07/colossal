//! One request and its response.

use std::future::poll_fn;
use std::pin::Pin;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use colossal_core::Time;
use hyper::body::{Body as _, Incoming};
use hyper::header::AUTHORIZATION;
use hyper::{HeaderMap, Request, Response, StatusCode};
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout, timeout_at};

use crate::answer::{Answer, Json};
use crate::ask::{Ask, How, Question, What};
use crate::key::{Key, Secret, Signature};
use crate::name::Path;
use crate::problem::{Code, Problem};
use crate::view;

use super::connection::{Busy, Connection};
use super::form::{Form, Stay};
use super::limits;
use super::node::{Asked, Next, Node, Said};
use super::response::{self, Body};
use super::room::Held;
use super::routes::{self, Route};
use super::stream::{Subject, tell};

type Result<T> = std::result::Result<T, Problem>;

/// What was read of a request.
struct Read {
    ask: Ask,
    stay: Stay,
    secret: Option<Secret>,
}

pub(super) async fn answer(
    node: Rc<Node>,
    connection: Rc<Connection>,
    request: Request<Incoming>,
) -> Response<Body> {
    let (head, body) = request.into_parts();
    let signature = match signature(&head.headers) {
        Ok(signature) => signature,
        Err(problem) => return response::problem(&problem),
    };
    let (route, names) = match routes::find(&head.method, head.uri.path()) {
        Ok(found) => found,
        Err(problem) => {
            let response = response::problem(&problem);
            if problem.code != Code::WrongMethod {
                return response;
            }
            return response::with_methods(response, &routes::methods(head.uri.path()));
        }
    };
    let read = async {
        let (body, held) = read_body(&node, signature, route, body).await?;
        let form = Form::new(names, head.uri.query(), head.headers, body)?;
        Ok((read(signature, route, form)?, held))
    };
    let (read, held) = match read.await {
        Ok(read) => read,
        Err(problem) => return response::problem(&problem),
    };
    let id = match read.ask.what {
        What::Change { id, .. } => Some(id),
        What::Question(_) => None,
    };
    let busy = connection.begin();
    let response = match respond(&node, read, held, busy).await {
        Ok(response) => response,
        Err(problem) => response::problem(&problem),
    };
    match id {
        Some(id) => response::with_id(response, id),
        None => response,
    }
}

/// The key in `Authorization: Bearer KEY`, of which only the hash goes on.
fn signature(headers: &HeaderMap) -> Result<Signature> {
    let mut values = headers.get_all(AUTHORIZATION).into_iter();
    let key = match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok().and_then(|value| {
            let (kind, key) = value.split_once(' ')?;
            let key: Key = key.trim().parse().ok()?;
            kind.eq_ignore_ascii_case("bearer").then_some(key)
        }),
        (_, _) => None,
    };
    let key = key.ok_or_else(|| Problem::denied(Code::NoKey))?;
    Ok(key.signature())
}

/// Reads the body that the route takes, as long as there is room and time. Only the first part of it comes
/// from anyone. To wait for the others, someone needs a key that the node knows, since what has come takes
/// room meanwhile.
async fn read_body(
    node: &Rc<Node>,
    signature: Signature,
    route: Route,
    mut body: Incoming,
) -> Result<(Vec<u8>, Option<Held>)> {
    let most = match route {
        Route::Question(_) | Route::Change(_) => 0,
        Route::Json(_) => limits::JSON_BYTES,
        Route::Text(_) => usize::try_from(colossal_core::limits::PROGRAM).unwrap_or(usize::MAX),
    };
    let too_large = || {
        let message = format!("the body has over {most} bytes");
        Problem::new(Code::TooLarge, message)
    };
    let announced = body.size_hint().lower();
    if announced > u64::try_from(most).expect("a length fits 64 bits") {
        return Err(too_large());
    }
    let end = Instant::now() + limits::BODY;
    let mut bytes = Vec::new();
    let mut held: Option<Held> = None;
    let mut is_checked = false;
    loop {
        let next = poll_fn(|context| Pin::new(&mut body).poll_frame(context));
        let Ok(next) = timeout_at(end, next).await else {
            let message = "the body didn't come within 60 seconds";
            return Err(Problem::new(Code::TooSlow, message));
        };
        let Some(frame) = next else {
            return Ok((bytes, held));
        };
        let frame = frame.map_err(|_| Problem::bad_request("the body broke off"))?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        if bytes.len() + data.len() > most {
            return Err(too_large());
        }
        let has_room = if let Some(held) = &mut held {
            held.grow(data.len())
        } else {
            held = node.room.take(data.len());
            held.is_some()
        };
        if !has_room {
            return Err(Problem::busy());
        }
        bytes.extend_from_slice(&data);
        if !is_checked && !body.is_end_stream() {
            check(node, signature).await?;
            is_checked = true;
        }
    }
}

/// Whether the node knows the key at all.
async fn check(node: &Rc<Node>, signature: Signature) -> Result<()> {
    let ask = Ask {
        signature,
        place: Path::default(),
        what: What::Question(Question::Me),
    };
    match node.ask(ask, false)?.answer().await.answer {
        Answer::Problem(problem) => Err(problem),
        Answer::Found(_) | Answer::Open(_) | Answer::Added(_) | Answer::Text(_) => Ok(()),
    }
}

fn read(signature: Signature, route: Route, mut form: Form) -> Result<Read> {
    let (place, what) = match route {
        Route::Question(read) => {
            let question = read(&mut form)?;
            let place = if question.has_place() {
                form.place()?
            } else {
                Path::default()
            };
            (place, What::Question(question))
        }
        Route::Change(read) | Route::Json(read) | Route::Text(read) => {
            let (now, random) = now_and_random()?;
            let id = form.id_of_change(now, random)?;
            let change = read(&mut form)?;
            let place = if change.has_place() {
                form.place()?
            } else {
                Path::default()
            };
            let how = match (form.is_dry_run()?, form.stay.follow()) {
                (true, _) => How::Try,
                (false, Some(follow)) => How::Follow(follow),
                (false, None) => How::Make,
            };
            (place, What::Change { id, change, how })
        }
    };
    form.finish()?;
    let ask = Ask {
        signature,
        place,
        what,
    };
    Ok(Read {
        ask,
        stay: form.stay,
        secret: form.secret,
    })
}

fn now_and_random() -> Result<(Time, u64)> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.ok().and_then(|now| u64::try_from(now.as_millis()).ok());
    let mut random = [0; 8];
    match (now, getrandom::fill(&mut random)) {
        (Some(now), Ok(())) => Ok((Time(now), u64::from_le_bytes(random))),
        (_, _) => Err(Problem::new(
            Code::Broken,
            "the machine has no clock or random numbers",
        )),
    }
}

/// Asks the node, and stays for as long as someone wants to.
async fn respond(
    node: &Rc<Node>,
    read: Read,
    held: Option<Held>,
    busy: Busy,
) -> Result<Response<Body>> {
    let Read { ask, stay, secret } = read;
    let id = match &ask.what {
        What::Change { id, .. } => Some(*id),
        What::Question(_) => None,
    };
    let subject = match &ask.what {
        What::Question(Question::Watch(_)) => Subject::Agent,
        What::Question(_) | What::Change { .. } => Subject::Request,
    };
    let is_try = matches!(ask.what, What::Change { how: How::Try, .. });
    let mut asked = node.ask(ask, stay != Stay::No && !is_try)?;
    drop(held);
    let Said { answer, held } = asked.answer().await;
    match answer {
        Answer::Found(Json(json)) => Ok(response::json(StatusCode::OK, json, held)),
        Answer::Text(text) => Ok(response::metrics(text)),
        Answer::Problem(problem) => Err(problem),
        Answer::Added(caller) => {
            let start = Key::start(caller);
            let secret = secret.as_ref().map_or("", Secret::reveal);
            let added = view::Added {
                id: id.map(|id| id.to_string()).unwrap_or_default(),
                person: caller.number.0,
                key: format!("{start}{secret}"),
            };
            Ok(response::json(StatusCode::OK, view::json(&added), None))
        }
        Answer::Open(json) => match stay {
            Stay::No => Ok(response::json(StatusCode::ACCEPTED, json.0, held)),
            Stay::For(patience) => wait(asked, json, patience).await,
            Stay::Watching => {
                let (events, reader) = mpsc::channel(1);
                let first = (json, held);
                tokio::task::spawn_local(async move {
                    tell(first, asked, subject, events).await;
                    drop(busy);
                });
                Ok(response::events(reader))
            }
        },
    }
}

/// Waits for the reply, or says at the end that it isn't there yet.
async fn wait(mut asked: Asked, now: Json, patience: Duration) -> Result<Response<Body>> {
    let last = async {
        loop {
            if let Next::Answer(said) = asked.next().await {
                return said;
            }
        }
    };
    let Ok(Said { answer, held }) = timeout(patience, last).await else {
        return Ok(response::json(StatusCode::ACCEPTED, now.0, None));
    };
    match answer {
        Answer::Found(json) => Ok(response::json(StatusCode::OK, json.0, held)),
        Answer::Open(json) => Ok(response::json(StatusCode::ACCEPTED, json.0, held)),
        Answer::Problem(problem) => Err(problem),
        Answer::Added(_) | Answer::Text(_) => Err(Problem::new(
            Code::Broken,
            "the node answered something else",
        )),
    }
}
