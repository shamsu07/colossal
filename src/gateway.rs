//! The gateway: makes the agents' external calls over HTTP and holds the credentials for them.
//!
//! An agent can only name an endpoint the gateway was given. It never sees the endpoint's URL or
//! credential, so neither reaches the agent or the journal. A call's request is the endpoint's
//! name, optionally followed by a newline and a body. The gateway POSTs the body to the endpoint
//! and returns the response body as the call's result. The call's id goes out as the
//! `Idempotency-Key` header, so a server that honours it runs a call that is made again after a
//! crash only once.

use std::collections::HashMap;
use std::time::Duration;

use wasmtime::{Result, bail, format_err};

use crate::Call;

/// Makes calls on the agents' behalf.
pub struct Gateway {
    http: ureq::Agent,
    endpoints: HashMap<Vec<u8>, Endpoint>,
}

struct Endpoint {
    url: String,
    /// Sent as a bearer token.
    credential: String,
}

impl Default for Gateway {
    /// A gateway with no endpoints.
    fn default() -> Self {
        let config = ureq::Agent::config_builder()
            // Calls go to the configured URL, never where a server redirects them.
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(30)))
            .build();
        Self {
            http: config.into(),
            endpoints: HashMap::new(),
        }
    }
}

impl Gateway {
    /// Lets agents call `name`: a POST to `url`, with `credential` as a bearer token.
    pub fn add_endpoint(&mut self, name: &str, url: &str, credential: &str) {
        let endpoint = Endpoint {
            url: url.into(),
            credential: credential.into(),
        };
        self.endpoints.insert(name.as_bytes().to_vec(), endpoint);
    }

    /// Makes `call` and returns the response body.
    ///
    /// An error means no answer came back, though the call may still have run. Make it again
    /// later: it keeps its id.
    pub fn call(&self, call: &Call) -> Result<Vec<u8>> {
        let (name, body) = match call.request.iter().position(|&byte| byte == b'\n') {
            Some(newline) => (&call.request[..newline], &call.request[newline + 1..]),
            None => (call.request.as_slice(), &[][..]),
        };
        let endpoint = self
            .endpoints
            .get(name)
            .ok_or_else(|| format_err!("no endpoint {:?}", String::from_utf8_lossy(name)))?;
        let mut response = self
            .http
            .post(&endpoint.url)
            .header("Authorization", format!("Bearer {}", endpoint.credential))
            .header("Idempotency-Key", format!("{:032x}", call.id))
            .send(body)?;
        if !response.status().is_success() {
            bail!("{} answered {}", endpoint.url, response.status());
        }
        Ok(response.body_mut().read_to_vec()?)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::{fs, thread};

    use super::*;
    use crate::{Runtime, Template};

    const COUNTER: &[u8] = include_bytes!(env!("COUNTER_WASM"));
    const CREDENTIAL: &str = "s3cr3t-token";

    /// Starts an API on localhost that answers every call with an amount of 1, if it carries
    /// `CREDENTIAL`. Returns its URL and the idempotency key of each call it received.
    fn amount_api() -> (String, Arc<Mutex<Vec<String>>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/amount", server.server_addr().to_ip().unwrap());
        let keys = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&keys);
        thread::spawn(move || {
            for request in server.incoming_requests() {
                let header = |name: &'static str| {
                    let header = request.headers().iter().find(|h| h.field.equiv(name))?;
                    Some(header.value.to_string())
                };
                let response = if header("Authorization") == Some(format!("Bearer {CREDENTIAL}")) {
                    received.lock().unwrap().extend(header("Idempotency-Key"));
                    tiny_http::Response::from_string("1")
                } else {
                    tiny_http::Response::from_string("").with_status_code(401)
                };
                request.respond(response).unwrap();
            }
        });
        (url, keys)
    }

    #[test]
    fn call_made_again_after_a_crash_keeps_its_id() {
        let (url, keys) = amount_api();
        let mut gateway = Gateway::default();
        gateway.add_endpoint("amount", &url, CREDENTIAL);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let template = Template::new(COUNTER).unwrap();
        let open = || {
            let mut runtime = Runtime::open(&path, 1, &[1]).unwrap();
            runtime.campaign().unwrap();
            runtime.add(1, &template).unwrap();
            runtime
        };

        let mut runtime = open();
        runtime.send(1, b"increment").unwrap();
        let calls = runtime.run().unwrap();
        gateway.call(&calls[0]).unwrap();

        // The process dies after the call is sent, before its result is recorded. The restart
        // releases the call again, and the gateway makes it again.
        let mut runtime = open();
        let calls = runtime.run().unwrap();
        let result = gateway.call(&calls[0]).unwrap();
        runtime.resume(&calls[0], &result).unwrap();
        runtime.run().unwrap();

        assert_eq!(runtime.state(1).unwrap()["count"], "1");
        let key = format!("{:032x}", calls[0].id);
        assert_eq!(
            *keys.lock().unwrap(),
            [key.clone(), key],
            "both sends carry one key, so the server runs the call once"
        );
        let journal = fs::read(&path).unwrap();
        assert!(
            !journal
                .windows(CREDENTIAL.len())
                .any(|bytes| bytes == CREDENTIAL.as_bytes()),
            "the credential never reaches the journal"
        );
    }
}
