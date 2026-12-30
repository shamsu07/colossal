use std::cell::{Cell, RefCell};
use std::io::Write;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ureq::Error;
use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs};
use ureq::unversioned::transport::NextTimeout;

use super::*;
use crate::network::Network;
use crate::price::{Format, Rates};
use crate::request::Headers;
use crate::testing::{KEY, LONG, Provider, Then, call_to, request_to, response};

mod failures;
mod tls;

/// Enough for eight of the longest answers.
const ANSWERS: u64 = 64 << 20;
const PRICE: Money = Money(5);
const WORST: Money = Money(1_000);

/// Short enough to wait for, and yet enough for a busy machine.
const WHILE: Duration = Duration::from_millis(1_500);

fn call(provider: SocketAddr) -> Call {
    call_to(&format!("http://{provider}"), 3)
}

fn caller() -> Caller {
    Caller::new(
        Arc::new(DefaultResolver::default()),
        TlsConfig::default(),
        ANSWERS,
    )
}

fn make(call: &Call) -> Evidence {
    caller().make(call, &Stop::default(), |_| ()).0
}

fn read(evidence: Evidence) -> (Answer, Money) {
    match evidence {
        Evidence::Answered { answer, cost } => (Answer::decode(&answer).unwrap(), cost),
        other => panic!("no answer: {other:?}"),
    }
}

fn read_response(evidence: Evidence) -> Response {
    match read(evidence) {
        (Answer::Response(response), PRICE) => response,
        other => panic!("no response at its price: {other:?}"),
    }
}

fn refusal(evidence: Evidence) -> Refusal {
    match read(evidence) {
        (Answer::Refused(refusal), Money::ZERO) => refusal,
        other => panic!("no refusal: {other:?}"),
    }
}

/// Knows one name, and says something else of it each time it is asked.
#[derive(Debug)]
struct Names(Mutex<Vec<Vec<&'static str>>>);

impl Resolver for Names {
    fn resolve(&self, uri: &Uri, _: &Config, _: NextTimeout) -> Result<ResolvedSocketAddrs, Error> {
        let mut said = self.0.lock().unwrap();
        assert!(!said.is_empty(), "asked once more than needed");
        let mut addresses = self.empty();
        for address in said.remove(0) {
            let address = address.parse::<IpAddr>().unwrap();
            addresses.push(SocketAddr::new(address, uri.port_u16().unwrap()));
        }
        Ok(addresses)
    }
}

fn names(said: &[&[&'static str]]) -> Arc<Names> {
    let said = said.iter().map(|addresses| addresses.to_vec());
    Arc::new(Names(Mutex::new(said.collect())))
}

fn caller_knowing(said: &[&[&'static str]]) -> Caller {
    Caller::new(names(said), TlsConfig::default(), ANSWERS)
}

/// The order of headers has no meaning.
fn sorted(request: &str) -> Vec<&str> {
    let mut lines = request.split("\r\n").collect::<Vec<_>>();
    lines.sort_unstable();
    lines
}

#[test]
fn nothing_but_the_key_changes_in_a_request() {
    let provider = Provider::saying(response(200, "", ""));
    let server = provider.address;
    let head = format!(
        "/v1/x?y=1 HTTP/1.1\r\nhost: {server}\r\nauthorization: Bearer {KEY}\r\nx-other: tool:a\r\n"
    );
    let mut call = call(server);
    for (method, body, sent) in [
        (
            Method::Post,
            "{ }",
            format!("POST {head}content-length: 3\r\n\r\n{{ }}"),
        ),
        (
            Method::Post,
            "",
            format!("POST {head}content-length: 0\r\n\r\n"),
        ),
        (Method::Get, "", format!("GET {head}\r\n")),
        (Method::Delete, "", format!("DELETE {head}\r\n")),
        (
            Method::Delete,
            "x",
            format!("DELETE {head}content-length: 1\r\n\r\nx"),
        ),
    ] {
        call.request = request_to(&format!("http://{server}"), method, body);
        make(&call);
        let (_, heard) = provider.heard().pop().unwrap();
        assert_eq!(sorted(&heard), sorted(&sent));
    }
}

#[test]
fn an_answer_comes_back_in_pieces_and_whole_at_its_price() {
    let (told, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let provider = Provider::new(move |_, stream| {
        let head = "HTTP/1.1 201 x\r\nX-A: \u{e9}\r\ntransfer-encoding: chunked\r\n\r\n";
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(b"5\r\nhello\r\n").unwrap();
        // The rest comes only once the first piece was handed on.
        wait.lock().unwrap().recv().unwrap();
        stream.write_all(b"6\r\n world\r\n0\r\n\r\n").unwrap();
        Then::Keep
    });
    let call = call(provider.address);
    let pieces = RefCell::new(Vec::new());
    let (evidence, _) = caller().make(&call, &Stop::default(), |piece| {
        pieces.borrow_mut().push((piece.at, piece.bytes));
        let _ = told.send(());
    });
    let response = read_response(evidence);
    assert_eq!(response.status, 201);
    assert_eq!(response.header("x-a"), Some("\u{c3}\u{a9}"));
    assert_eq!(response.body, b"hello world");
    let expected = [(0, b"hello".to_vec()), (5, b" world".to_vec())];
    assert_eq!(pieces.into_inner(), expected);
}

#[test]
fn an_answer_that_doesnt_say_its_cost_costs_the_most() {
    let rates = Rates {
        input: Money(2),
        cache_read: Money(1),
        cache_write: Money(3),
        long_cache_write: Money(4),
        output: Money(7),
    };
    let by_tokens = Meter::Tokens {
        format: Format::Messages,
        rates,
        beyond: None,
    };
    let cost = |meter, body| {
        let mut call = call(Provider::saying(response(200, "", body)).address);
        call.meter = meter;
        read(make(&call)).1
    };
    let used = r#"{"usage":{"input_tokens":3,"output_tokens":2}}"#;
    assert_eq!(cost(Some(by_tokens), used), Money(20));
    assert_eq!(cost(Some(by_tokens), "{}"), WORST);
    assert_eq!(cost(None, used), WORST);
}

#[test]
fn errors_and_redirects_are_answers_without_pieces() {
    let elsewhere = Provider::saying(response(200, "", ""));
    for status in [302, 307, 400, 401, 404, 500, 502] {
        let header = format!("location: http://{}/v1\r\n", elsewhere.address);
        let provider = Provider::saying(response(status, &header, "why"));
        let call = call(provider.address);
        let (evidence, _) = caller().make(&call, &Stop::default(), |_| panic!("a piece"));
        let response = read_response(evidence);
        assert_eq!((response.status, &*response.body), (status, &b"why"[..]));
        assert_eq!(provider.heard().len(), 1);
    }
    assert!(elsewhere.heard().is_empty());
}

#[test]
fn a_provider_that_turns_a_call_away_gets_the_pause_that_it_asks_for() {
    for (status, header, pause) in [
        (429, "retry-after: 7\r\n", 7_000),
        (503, "", 0),
        (529, "retry-after: soon\r\n", 0),
    ] {
        let provider = Provider::saying(response(status, header, "later"));
        let failed = Evidence::Failed {
            cost: Money::ZERO,
            pause: Millis(pause),
        };
        let mut call = call(provider.address);
        for sending in [Sending::Repeat, Sending::Keyed] {
            call.terms.sending = sending;
            assert_eq!(make(&call), failed);
        }
        // Nobody tries this one again, so its code gets to know why.
        call.terms.sending = Sending::Once;
        let response = read_response(make(&call));
        assert_eq!((response.status, &*response.body), (status, &b"later"[..]));
        assert_eq!(response.header("retry-after").is_some(), !header.is_empty());
    }
}

#[test]
fn an_answer_over_the_calls_room_is_cut_off_and_costs_the_most() {
    let (closed, wait) = mpsc::channel();
    let endless = Provider::new(move |_, stream| {
        let head = "HTTP/1.1 200 x\r\ncontent-length: 1000000000000\r\n\r\n";
        stream.write_all(head.as_bytes()).unwrap();
        while stream.write_all(&[b'x'; 1024]).is_ok() {}
        closed.send(()).unwrap();
        Then::Close
    });
    assert_eq!(
        make(&call(endless.address)),
        too_long(&call_to("http://a.test", 3))
    );
    wait.recv_timeout(LONG).unwrap();

    let provider = Provider::saying(response(200, "a: bcd\r\n", "hello"));
    let mut call = call(provider.address);
    let response = read_response(make(&call));
    let len = length(Answer::Response(response).encode().len());
    for (room, fits) in [(len, true), (len - 1, false)] {
        call.terms.room = room;
        let (answer, _) = read(make(&call));
        assert_eq!(answer != Answer::TooLong, fits, "{room}");
    }
}

#[test]
fn no_answer_holds_the_key() {
    // It says all that it heard, a few bytes at a time, and at the end what could be a key.
    let provider = Provider::new(|request, stream| {
        let key = request.split_once("Bearer ").unwrap().1;
        let key = key.split_once("\r\n").unwrap().0;
        let head = format!("HTTP/1.1 200 {key}\r\nx-{key}: a\r\nx-a: b{key}{key}\r\n\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        for part in format!("{request}{key}{key}sk-1").as_bytes().chunks(3) {
            stream.write_all(part).unwrap();
            stream.flush().unwrap();
            thread::yield_now();
        }
        Then::Close
    });
    let call = call(provider.address);
    let pieces = RefCell::new(Vec::new());
    let (evidence, _) = caller().make(&call, &Stop::default(), |piece| {
        pieces.borrow_mut().extend(piece.bytes);
    });
    let response = read_response(evidence);
    assert_eq!(response.header("x-a"), Some("btool:atool:a"));
    assert_eq!(response.header("x-tool:a"), Some("a"));
    let body = String::from_utf8(response.body).unwrap();
    assert!(body.contains("Bearer tool:a"));
    assert!(body.ends_with("tool:atool:ask-1"));
    assert!(!body.contains(KEY));
    assert_eq!(pieces.into_inner(), body.as_bytes());
}

#[test]
fn a_call_that_the_tool_doesnt_cover_is_refused() {
    let provider = Provider::saying(response(200, "", ""));
    let server = format!("http://{}", provider.address);
    let mut call = call(provider.address);
    call.request = request_to(&server, Method::Get, "a body");
    assert_eq!(refusal(make(&call)), Refusal::Body);
    call.request = request_to("http://127.0.0.1:1", Method::Post, "");
    assert_eq!(refusal(make(&call)), Refusal::NotCovered);
    call.request.pop();
    call.request.pop();
    assert_eq!(refusal(make(&call)), Refusal::Unreadable);
    assert!(provider.heard().is_empty());
}

#[test]
fn a_name_is_refused_if_any_of_its_addresses_is_forbidden() {
    let provider = Provider::new(|_, stream| {
        stream.write_all(response(200, "", "").as_bytes()).unwrap();
        Then::Keep
    });
    let port = provider.address.port();
    let mut call = call_to(&format!("http://a.test:{port}"), 3);
    call.tool.network = Network::Public;
    for said in ["127.0.0.1", "::1", "::ffff:127.0.0.1", "10.0.0.1"] {
        let caller = caller_knowing(&[&[said]]);
        let evidence = caller.make(&call, &Stop::default(), |_| ()).0;
        assert_eq!(refusal(evidence), Refusal::Network, "{said}");
    }
    call.tool.network = Network::Private;
    let caller = caller_knowing(&[&["127.0.0.1", "169.254.169.254"]]);
    let evidence = caller.make(&call, &Stop::default(), |_| ()).0;
    assert_eq!(refusal(evidence), Refusal::Network);
    assert!(provider.heard().is_empty());

    // A call asks once, so there is no other answer that it could go by.
    let caller = caller_knowing(&[&["127.0.0.1"], &["169.254.169.254"]]);
    let make = |call: &Call| caller.make(call, &Stop::default(), |_| ()).0;
    read_response(make(&call));
    assert_eq!(refusal(make(&call)), Refusal::Network);
    assert_eq!(provider.heard().len(), 1);
}

#[test]
fn a_keyed_call_has_the_same_key_each_time_whatever_the_code_says() {
    let provider = Provider::saying(response(200, "", ""));
    let mut call = call(provider.address);
    let mut request = Request::decode(&call.request).unwrap();
    let own = ("idempotency-key".to_owned(), "own".to_owned());
    request.headers = Headers::try_from(vec![own]).unwrap();
    call.request = request.encode();
    make(&call);
    call.terms.sending = Sending::Keyed;
    make(&call);
    call.attempt.number = 2;
    make(&call);
    call.attempt.call.effect.place = 4;
    make(&call);
    let keys = provider.heard().into_iter().map(|(_, request)| {
        let keys = request.lines().filter_map(|line| {
            let key = line.strip_prefix("idempotency-key: ")?;
            Some(key.to_owned())
        });
        keys.collect::<Vec<_>>().join(" and ")
    });
    let name = "000000000000000000000000000000ab-7-1-2";
    let [third, fourth] = [3, 4].map(|place| format!("{name}-{place}"));
    assert_eq!(
        keys.collect::<Vec<_>>(),
        ["own".to_owned(), third.clone(), third, fourth]
    );
}

fn say(mut stream: &TcpStream, answer: &str) {
    stream.write_all(answer.as_bytes()).unwrap();
}

/// Both hold some of the memory, and both need more than is left.
#[test]
fn long_answers_that_share_the_memory_all_end_well() {
    const PART: usize = 64 << 10;
    let long = "x".repeat(SHORT + 2 * PART);
    let provider = Provider::saying(response(200, "", &long));
    let mut caller = caller();
    caller.room = Room::new(length(2 * PART));
    let mut call = call(provider.address);
    call.patience.silence = WHILE;
    let make = |here: mpsc::Sender<()>, there: mpsc::Receiver<()>| {
        let is_waiting = Cell::new(true);
        let tell = |piece: Piece| {
            let end = piece.at + length(piece.bytes.len());
            // So early that neither has to wait for memory before the other is here.
            if end >= length(SHORT + PART / 2) && is_waiting.replace(false) {
                // Unlike a barrier, this fails if the other call has ended.
                here.send(()).unwrap();
                there.recv().unwrap();
                // How long the answer has taken so far doesn't shorten a wait for memory.
                thread::sleep(call.patience.silence + Duration::from_millis(50));
            }
        };
        let (evidence, _share) = caller.make(&call, &Stop::default(), tell);
        assert_eq!(read_response(evidence).body.len(), long.len());
    };
    let (one, other) = (mpsc::channel(), mpsc::channel());
    thread::scope(|scope| {
        scope.spawn(|| make(one.0, other.1));
        scope.spawn(|| make(other.0, one.1));
    });
}

#[test]
fn a_stopped_call_that_waits_for_memory_gives_back_what_it_held() {
    const ROOM: usize = 64 << 10;
    let provider = Provider::saying(response(200, "", &"x".repeat(SHORT + 2 * ROOM)));
    let mut caller = caller();
    caller.room = Room::new(length(ROOM));
    let stop = Stop::default();
    // This one goes on beyond the room, so that the call can't.
    let mut other = caller.room.share();
    assert!(other.grow(length(ROOM) + 1, Duration::ZERO, &stop));
    let mut call = call(provider.address);
    call.patience.silence = call.patience.whole;
    let (told, heard) = mpsc::channel();
    let tell = move |piece: Piece| told.send(piece.at).unwrap();
    let began = Instant::now();
    thread::scope(|scope| {
        let made = scope.spawn(|| caller.make(&call, &stop, tell).0);
        // Soon after this it needs more than there is.
        while heard.recv().unwrap() < length(SHORT) {}
        thread::sleep(Duration::from_millis(200));
        assert!(!made.is_finished());
        caller.stop(&stop);
        assert_eq!(made.join().unwrap(), Evidence::Lost);
    });
    assert!(began.elapsed() < call.patience.whole / 2);
    let mut next = caller.room.share();
    assert!(next.grow(length(ROOM), Duration::ZERO, &stop));
}
