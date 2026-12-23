//! The gateway process: makes one tenant's calls, each on a thread of its own, since a call mostly
//! waits on the network, and answers each by id as soon as it returns.
//!
//! Before it takes its endpoints, a gateway locks itself down (see `sandbox`): it may connect out
//! over IP and resolve names, but it can open no other file and reach no Unix socket. So a server
//! whose response takes a gateway over gets one tenant's credentials, never the journal or another
//! tenant's.

use std::collections::HashMap;
use std::io::{self, Read};
use std::thread;
use std::time::{Duration, Instant};

use super::{CALL_TIME, Failure, MAX_BODY, code, secure_uri};
use crate::Result;
use crate::agent::CallId;
use crate::record::{Reader, put_bytes, read_frame, write_frame};
use crate::sandbox::{Sandbox, lock_down};

/// Between a call's first two attempts. Each later wait is twice as long.
const RETRY_AFTER: Duration = Duration::from_millis(100);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(5);

/// Runs this process as a tenant's gateway: takes the tenant's endpoints, then makes the calls the
/// node sends on stdin, each on a thread of its own, and answers each on stdout as it returns,
/// until stdin closes.
pub fn serve_gateway() -> Result<()> {
    lock_down(Sandbox::Gateway)?;
    write_frame(&mut io::stdout().lock(), &[])?;
    let mut requests = io::stdin().lock();
    let gateway = Gateway::new(Reader(&read_frame(&mut requests, u64::MAX)?))?;
    thread::scope(|scope| {
        loop {
            let request = match read_frame(&mut requests, 16 + 8 + MAX_BODY as u64) {
                Ok(request) => request,
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                Err(err) => return Err(err.into()),
            };
            let mut request = Reader(&request);
            let id = CallId(request.u128()?);
            let body = request.bytes()?.to_vec();
            let gateway = &gateway;
            let thread = thread::Builder::new();
            let made = thread.spawn_scoped(scope, move || answer(id, gateway.call(id, &body)));
            if made.is_err() {
                answer(id, Err(Failure::Unavailable));
            }
        }
    })
}

fn answer(id: CallId, result: Result<Vec<u8>, Failure>) {
    let mut frame = id.0.to_le_bytes().to_vec();
    match result {
        Ok(body) => {
            frame.push(code::OK);
            put_bytes(&mut frame, &body);
        }
        Err(Failure::Missing) => frame.push(code::MISSING),
        Err(Failure::Insecure) => frame.push(code::INSECURE),
        Err(Failure::Provider) => frame.push(code::PROVIDER),
        Err(Failure::Oversized) => frame.push(code::OVERSIZED),
        Err(Failure::Unavailable) => frame.push(code::UNAVAILABLE),
    }
    // If the node has gone, nothing waits for the answer.
    let _ = write_frame(&mut io::stdout().lock(), &frame);
}

/// A tenant's endpoints, inside its gateway.
struct Gateway {
    http: ureq::Agent,
    endpoints: HashMap<Vec<u8>, Endpoint>,
}

struct Endpoint {
    url: String,
    /// A bearer token.
    credential: String,
}

impl Gateway {
    fn new(mut endpoints: Reader<'_>) -> Result<Self> {
        // Never follow a redirect: a server must not steer a credential elsewhere.
        let config = ureq::Agent::config_builder().max_redirects(0).build();
        let mut gateway = Self {
            http: config.into(),
            endpoints: HashMap::new(),
        };
        while !endpoints.0.is_empty() {
            let name = endpoints.bytes()?.to_vec();
            let endpoint = Endpoint {
                url: endpoints.string()?,
                credential: endpoints.string()?,
            };
            gateway.endpoints.insert(name, endpoint);
        }
        Ok(gateway)
    }

    /// Returns the response body. The provider deduplicates by key, so a failure that may pass is
    /// tried again for as long as the node waits.
    fn call(&self, id: CallId, request: &[u8]) -> Result<Vec<u8>, Failure> {
        let (name, body) = match request.iter().position(|&byte| byte == b'\n') {
            Some(newline) => (&request[..newline], &request[newline + 1..]),
            None => (request, &[][..]),
        };
        let endpoint = self.endpoints.get(name).ok_or(Failure::Missing)?;
        let uri = secure_uri(&endpoint.url).ok_or(Failure::Insecure)?;
        let deadline = Instant::now() + CALL_TIME;
        let mut wait = RETRY_AFTER;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Some(body) = self.attempt(&uri, &endpoint.credential, id, body, left)? {
                return Ok(body);
            }
            if deadline.saturating_duration_since(Instant::now()) <= wait {
                return Err(Failure::Provider);
            }
            thread::sleep(wait);
            wait = (2 * wait).min(MAX_RETRY_AFTER);
        }
    }

    /// Returns the response body, or `None` after a failure that may pass.
    fn attempt(
        &self,
        uri: &ureq::http::Uri,
        credential: &str,
        id: CallId,
        body: &[u8],
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>, Failure> {
        let sent = self
            .http
            .post(uri)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("Authorization", format!("Bearer {credential}"))
            .header("Idempotency-Key", id.to_string())
            .send(body);
        let mut response = match sent {
            Ok(response) if response.status().is_success() => response,
            Err(ureq::Error::StatusCode(408 | 429 | 500..)) => return Ok(None),
            Ok(_) | Err(ureq::Error::StatusCode(_)) => return Err(Failure::Provider),
            Err(_) => return Ok(None),
        };
        let mut bytes = Vec::new();
        let read = response
            .body_mut()
            .as_reader()
            .take(MAX_BODY as u64 + 1)
            .read_to_end(&mut bytes);
        if bytes.len() > MAX_BODY {
            return Err(Failure::Oversized);
        }
        Ok(read.is_ok().then_some(bytes))
    }
}
