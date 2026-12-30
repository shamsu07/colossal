//! A provider on this machine that does what a test tells it, and calls to it. It lasts as long as
//! the test's process.

#![expect(clippy::unwrap_used, reason = "tests may unwrap")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use colossal_core::{
    AgentId, AgentRef, Attempt, CallName, EffectId, Money, RecordNumber, Sending, StepNumber,
    Terms, Time, TurnNumber,
};

use crate::{Call, Headers, Key, Meter, Method, Network, Patience, Request, Secret, Tool};

/// The key of [`call_to`]'s tool.
pub const KEY: &str = "sk-12345678";

/// Longer than anything takes that a test waits for, even on a busy machine.
pub const LONG: Duration = Duration::from_secs(20);

/// What becomes of a connection after an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Keep,
    Close,
}

#[derive(Clone, Debug)]
pub struct Provider {
    pub address: SocketAddr,
    /// All requests so far, each with the number of its connection.
    heard: Arc<Mutex<Vec<(usize, String)>>>,
}

impl Provider {
    /// `answer` gets each request once all of it is there.
    pub fn new(answer: impl Fn(&str, &mut TcpStream) -> Then + Send + Sync + 'static) -> Self {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let requests = heard.clone();
        let address = Self::raw(move |number, mut stream| {
            while let Some(request) = read_request(&stream) {
                requests.lock().unwrap().push((number, request.clone()));
                if answer(&request, &mut stream) == Then::Close {
                    return;
                }
            }
        });
        Self { address, heard }
    }

    /// `serve` gets each connection as it opens.
    pub fn raw(serve: impl Fn(usize, TcpStream) + Send + Sync + 'static) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let serve = Arc::new(serve);
        thread::spawn(move || {
            for (number, stream) in listener.incoming().enumerate() {
                let serve = serve.clone();
                let stream = stream.unwrap();
                thread::Builder::new()
                    .stack_size(128 << 10)
                    .spawn(move || serve(number, stream))
                    .unwrap();
            }
        });
        address
    }

    /// One that sends these bytes, whatever it is asked, and closes the connection.
    pub fn saying(answer: impl Into<Vec<u8>>) -> Self {
        let answer = answer.into();
        Self::new(move |_, stream| {
            // The gateway may have had enough.
            let _ = stream.write_all(&answer);
            Then::Close
        })
    }

    pub fn heard(&self) -> Vec<(usize, String)> {
        self.heard.lock().unwrap().clone()
    }
}

/// An answer with a length, after which the connection can be kept.
pub fn response(status: u16, headers: &str, body: &str) -> String {
    let len = body.len();
    format!("HTTP/1.1 {status} x\r\n{headers}content-length: {len}\r\n\r\n{body}")
}

fn read_request(stream: &TcpStream) -> Option<String> {
    let mut stream = BufReader::new(stream);
    let mut request = String::new();
    let mut len = 0;
    while !request.ends_with("\r\n\r\n") {
        let before = request.len();
        if stream.read_line(&mut request).ok()? == 0 {
            return None;
        }
        if let Some(value) = request[before..].strip_prefix("content-length: ") {
            len = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; len];
    stream.read_exact(&mut body).ok()?;
    Some(request + &String::from_utf8(body).ok()?)
}

/// A `repeat` call to a tool that may be in a private network, whose key goes into
/// `authorization`. The calls of one agent differ by their place. A test about time gives its call
/// less patience.
pub fn call_to(server: &str, place: u16) -> Call {
    let name = CallName {
        agent: AgentRef {
            id: AgentId(0xab),
            birth: RecordNumber(7),
        },
        effect: EffectId {
            turn: TurnNumber(1),
            step: StepNumber(2),
            place,
        },
    };
    Call {
        attempt: Attempt {
            call: name,
            number: 1,
        },
        tool: Tool {
            name: "a".to_owned(),
            address: format!("{server}/v1").parse().unwrap(),
            network: Network::Private,
            secret: Some(Secret {
                header: "authorization".to_owned(),
                key: Key::try_from(KEY.to_owned()).unwrap(),
            }),
        },
        request: request_to(server, Method::Post, "{}"),
        terms: Terms {
            sending: Sending::Repeat,
            worst: Money(1_000),
            room: 1 << 20,
        },
        meter: Some(Meter::Each(Money(5))),
        deadline: Time(u64::MAX),
        patience: Patience {
            connect: LONG,
            silence: LONG,
            whole: 3 * LONG,
        },
    }
}

/// A request that asks for the key in the right header, and in a wrong one.
pub fn request_to(server: &str, method: Method, body: &str) -> Vec<u8> {
    let headers = [("authorization", "Bearer tool:a"), ("x-other", "tool:a")];
    let headers = headers.map(|(name, value)| (name.to_owned(), value.to_owned()));
    let request = Request {
        method,
        address: format!("{server}/v1/x?y=1").parse().unwrap(),
        headers: Headers::try_from(headers.to_vec()).unwrap(),
        body: body.into(),
    };
    request.encode()
}
