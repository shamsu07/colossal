//! The gateway process: makes one tenant's calls, each on a thread of its own, since a call mostly
//! waits on the network, and answers each by id as soon as it returns. The threads share a budget for
//! large replies, which one holds from before it reads the reply until the node has taken it.
//!
//! Before it takes its endpoints, a gateway locks itself down (see `sandbox`): it may connect out
//! over IP and resolve names, but it can open no other file and reach no Unix socket. So a server
//! whose response takes a gateway over gets one tenant's credentials, never the journal or another
//! tenant's.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use std::{process, thread};

use super::preview::Watched;
use super::{
    CALL_TIME, Failure, MAX_BODY, PER_TENANT, Preview, code, raise_open_files, secure_uri,
};
use crate::Result;
use crate::agent::CallId;
use crate::record::{Reader, read_frame};
use crate::sandbox::{Sandbox, lock_down};

/// How long resolving a host's name may take, and then connecting to it, before the next attempt.
const CONNECT_TIME: Duration = Duration::from_secs(10);
/// The most to wait between a call's first two attempts. Each later wait is twice as long.
const RETRY_AFTER: Duration = Duration::from_millis(100);
/// As in the AWS SDKs: a tenant's 256 calls must not bury a provider that is coming back.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(20);
/// What each reply may hold without asking. A model's streamed answer doesn't say how long it is, so
/// past this it would hold 8 MiB for as long as it takes, and only eight could at once.
const SMALL_REPLY: usize = 256 << 10;
/// What the replies over `SMALL_REPLY` may hold together.
const MAX_REPLIES: usize = 64 << 20;

/// Runs this process as a tenant's gateway: takes the tenant's endpoints, then makes the calls the
/// node sends on stdin, each on a thread of its own, and answers each on stdout as it returns,
/// until stdin closes.
pub fn serve_gateway() -> Result<()> {
    raise_open_files()?;
    lock_down(Sandbox::Gateway)?;
    let mut requests = io::stdin().lock();
    let gateway = Gateway::new(Reader(&read_frame(&mut requests, u64::MAX)?))?;
    thread::scope(|scope| {
        loop {
            let request = match read_frame(&mut requests, 16 + 8 + MAX_BODY as u64) {
                Ok(request) => request,
                // The node has gone, and whichever leads next makes the calls again. Returning
                // would wait for them first, for minutes.
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => process::exit(0),
                Err(err) => return Err(err.into()),
            };
            let mut request = Reader(&request);
            let id = CallId(request.u128()?);
            let body = request.bytes()?.to_vec();
            let gateway = &gateway;
            let thread = thread::Builder::new();
            let made = thread.spawn_scoped(scope, move || {
                answer(id, &gateway.call(id, &body, Instant::now() + CALL_TIME));
            });
            if made.is_err() {
                answer(id, &Err(Failure::Unavailable));
            }
        }
    })
}

fn answer(id: CallId, result: &Result<Reply<'_>, Failure>) {
    let mut head = id.0.to_le_bytes().to_vec();
    let mut body = &[][..];
    match result {
        Ok(reply) => {
            head.push(code::OK);
            head.extend((reply.body.len() as u64).to_le_bytes());
            body = &reply.body;
        }
        Err(Failure::Missing) => head.push(code::MISSING),
        Err(Failure::Insecure) => head.push(code::INSECURE),
        Err(Failure::Refused(status)) => {
            head.push(code::REFUSED);
            head.extend(status.to_le_bytes());
        }
        Err(Failure::Unknown) => head.push(code::UNKNOWN),
        Err(Failure::Oversized) => head.push(code::OVERSIZED),
        Err(Failure::Unavailable) => head.push(code::UNAVAILABLE),
    }
    // If the node has gone, nothing waits for the answer.
    let _ = write_answer(&head, body);
}

/// Tells the node what call `id` has received since the last time.
fn tell(id: CallId, part: &Preview) {
    let mut frame = id.0.to_le_bytes().to_vec();
    frame.push(code::PART);
    part.encode(&mut frame);
    // As for an answer.
    let _ = write_answer(&frame, &[]);
}

/// Writes one frame from where its parts are, since a copy would double what a large reply takes.
fn write_answer(head: &[u8], body: &[u8]) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(&((head.len() + body.len()) as u64).to_le_bytes())?;
    stdout.write_all(head)?;
    stdout.write_all(body)?;
    stdout.flush()
}

/// A response's body, and the room it holds until it is dropped.
struct Reply<'a> {
    body: Vec<u8>,
    _room: Option<Taken<'a>>,
}

/// Memory that the calls' threads share. Each takes all it may need at once, so that none waits
/// for more while it holds some.
struct Room {
    left: Mutex<usize>,
    freed: Condvar,
}

struct Taken<'a> {
    room: &'a Room,
    bytes: usize,
}

impl Room {
    /// Waits for `bytes` to be free, or returns `None` if they aren't by `deadline`.
    fn take(&self, bytes: usize, deadline: Instant) -> Option<Taken<'_>> {
        let left = self.left.lock().expect("no thread panics with the lock");
        let wait = deadline.saturating_duration_since(Instant::now());
        let (mut left, waited) = self
            .freed
            .wait_timeout_while(left, wait, |left| *left < bytes)
            .expect("no thread panics with the lock");
        if waited.timed_out() {
            return None;
        }
        *left -= bytes;
        Some(Taken { room: self, bytes })
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        *self
            .room
            .left
            .lock()
            .expect("no thread panics with the lock") += self.bytes;
        self.room.freed.notify_all();
    }
}

/// A tenant's endpoints, inside its gateway.
struct Gateway {
    http: ureq::Agent,
    endpoints: HashMap<Vec<u8>, Endpoint>,
    room: Room,
}

struct Endpoint {
    url: String,
    /// A bearer token.
    credential: String,
    /// Whether the node hears of a reply while it arrives.
    streams: bool,
}

impl Gateway {
    fn new(mut endpoints: Reader<'_>) -> Result<Self> {
        let config = ureq::Agent::config_builder()
            // Never follow a redirect: a server must not steer a credential elsewhere.
            .max_redirects(0)
            .timeout_resolve(Some(CONNECT_TIME))
            .timeout_connect(Some(CONNECT_TIME))
            // Calls in step may all go to one host. A new connection costs a TLS handshake.
            .max_idle_connections(PER_TENANT)
            .max_idle_connections_per_host(PER_TENANT)
            // Every connection holds its buffers, twice over with TLS, even while it is idle. One
            // must take a response's head whole, which may be 64 KiB.
            .input_buffer_size(64 << 10)
            .output_buffer_size(16 << 10)
            .build();
        let mut gateway = Self {
            http: config.into(),
            endpoints: HashMap::new(),
            room: Room {
                left: Mutex::new(MAX_REPLIES),
                freed: Condvar::new(),
            },
        };
        while !endpoints.0.is_empty() {
            let name = endpoints.bytes()?.to_vec();
            let endpoint = Endpoint {
                url: endpoints.string()?,
                credential: endpoints.string()?,
                streams: endpoints.byte()? != 0,
            };
            gateway.endpoints.insert(name, endpoint);
        }
        Ok(gateway)
    }

    /// The provider deduplicates by key, so a failure that may pass is tried again until `deadline`.
    fn call(&self, id: CallId, request: &[u8], deadline: Instant) -> Result<Reply<'_>, Failure> {
        let (name, body) = match request.iter().position(|&byte| byte == b'\n') {
            Some(newline) => (&request[..newline], &request[newline + 1..]),
            None => (request, &[][..]),
        };
        let endpoint = self.endpoints.get(name).ok_or(Failure::Missing)?;
        let uri = secure_uri(&endpoint.url).ok_or(Failure::Insecure)?;
        let mut retries = 0;
        loop {
            if let Some(reply) = self.attempt(&uri, endpoint, id, body, deadline)? {
                return Ok(reply);
            }
            let wait = retry_after(id, retries);
            if deadline.saturating_duration_since(Instant::now()) <= wait {
                return Err(Failure::Unknown);
            }
            thread::sleep(wait);
            retries += 1;
        }
    }

    /// Returns `None` after a failure that may pass.
    fn attempt(
        &self,
        uri: &ureq::http::Uri,
        endpoint: &Endpoint,
        id: CallId,
        body: &[u8],
        deadline: Instant,
    ) -> Result<Option<Reply<'_>>, Failure> {
        let left = deadline.saturating_duration_since(Instant::now());
        let sent = self
            .http
            .post(uri)
            .config()
            .timeout_global(Some(left))
            .build()
            .header("Authorization", format!("Bearer {}", endpoint.credential))
            .header("Idempotency-Key", id.to_string())
            .send(body);
        let mut response = match sent {
            Ok(response) if response.status().is_success() => response,
            // 409 can mean that an attempt before this one is still running, maybe another node's.
            Err(ureq::Error::StatusCode(408 | 409 | 429 | 500..)) => return Ok(None),
            Ok(redirect) => return Err(Failure::Refused(redirect.status().as_u16())),
            Err(ureq::Error::StatusCode(status)) => return Err(Failure::Refused(status)),
            Err(_) => return Ok(None),
        };
        let most = match response.body().content_length() {
            Some(len) => usize::try_from(len).unwrap_or(usize::MAX),
            None => MAX_BODY,
        };
        if most > MAX_BODY {
            return Err(Failure::Oversized);
        }
        let reply = response.body_mut().as_reader();
        let reply: Box<dyn Read> = if endpoint.streams {
            let watched = Watched::new(reply, |part: &Preview| tell(id, part));
            Box::new(watched.map_err(|_| Failure::Unavailable)?)
        } else {
            Box::new(reply)
        };
        let mut reader = reply.take(SMALL_REPLY as u64);
        let mut body = Vec::new();
        let mut read = reader.read_to_end(&mut body);
        let mut room = None;
        if body.len() == SMALL_REPLY {
            room = Some(self.room.take(most, deadline).ok_or(Failure::Unknown)?);
            body.reserve_exact(most + 1 - SMALL_REPLY);
            reader.set_limit((MAX_BODY + 1 - SMALL_REPLY) as u64);
            read = reader.read_to_end(&mut body);
        }
        if body.len() > MAX_BODY {
            return Err(Failure::Oversized);
        }
        Ok(read.is_ok().then_some(Reply { body, _room: room }))
    }
}

/// How long call `id` waits before it is tried again, after `retries` earlier times: from half of the
/// most to all of it, by its id, which is random, so that calls that failed together spread out.
fn retry_after(id: CallId, retries: u32) -> Duration {
    let most = RETRY_AFTER.saturating_mul(2_u32.saturating_pow(retries));
    let part = u32::try_from(id.0 % 1_000).expect("less than 1,000");
    most.min(MAX_RETRY_AFTER) * (1_000 + part) / 2_000
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;
    use crate::record::put_bytes;

    #[test]
    fn a_provider_that_never_answers_leaves_the_outcome_unknown() {
        // It takes connections, but nothing reads them.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let gone = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
        for address in [silent.local_addr(), gone] {
            let mut endpoints = Vec::new();
            for field in ["lookup", &format!("http://{}", address.unwrap()), "key"] {
                put_bytes(&mut endpoints, field.as_bytes());
            }
            endpoints.push(0);
            let gateway = Gateway::new(Reader(&endpoints)).unwrap();
            let deadline = Instant::now() + Duration::from_millis(300);
            let result = gateway.call(CallId(1), b"lookup", deadline);
            assert!(matches!(result, Err(Failure::Unknown)));
        }
    }

    #[test]
    fn calls_that_fail_together_spread_out_and_slow_down() {
        let waits = |retries| [0, 500].map(|id| retry_after(CallId(id), retries).as_millis());
        assert_eq!(waits(0), [50, 75]);
        assert_eq!(waits(5), [1_600, 2_400]);
        assert_eq!(waits(100), [10_000, 15_000]);
    }
}
