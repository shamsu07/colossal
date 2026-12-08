//! Makes agents' external calls over HTTP, holding the URLs and credentials they never see.
//!
//! A request is an endpoint name, optionally followed by a newline and a body to POST. The call id
//! goes out as `Idempotency-Key`, so a server that honours it runs a repeated call once.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use crate::{Call, Error, Result};

pub struct Gateway {
    http: ureq::Agent,
    endpoints: HashMap<Vec<u8>, Endpoint>,
}

struct Endpoint {
    url: String,
    /// A bearer token.
    credential: String,
}

impl Default for Gateway {
    fn default() -> Self {
        // Never follow a redirect: a server must not steer a credential elsewhere.
        let config = ureq::Agent::config_builder()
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
    pub fn add_endpoint(&mut self, name: &str, url: &str, credential: &str) {
        let endpoint = Endpoint {
            url: url.into(),
            credential: credential.into(),
        };
        self.endpoints.insert(name.as_bytes().to_vec(), endpoint);
    }

    /// Returns the response body. On error the call may still have run; retrying is safe because
    /// it keeps its id.
    pub fn call(&self, call: &Call) -> Result<Vec<u8>> {
        let (name, body) = match call.request.iter().position(|&byte| byte == b'\n') {
            Some(newline) => (&call.request[..newline], &call.request[newline + 1..]),
            None => (call.request.as_slice(), &[][..]),
        };
        let endpoint = self
            .endpoints
            .get(name)
            .ok_or_else(|| Error::NoEndpoint(String::from_utf8_lossy(name).into_owned()))?;
        let mut response = self
            .http
            .post(&endpoint.url)
            .header("Authorization", format!("Bearer {}", endpoint.credential))
            .header("Idempotency-Key", call.id.to_string())
            .send(body)?;
        Ok(response.body_mut().read_to_vec()?)
    }
}

impl fmt::Debug for Gateway {
    // Names only: URLs and credentials stay out of logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<_> = self
            .endpoints
            .keys()
            .map(|name| String::from_utf8_lossy(name))
            .collect();
        f.debug_struct("Gateway")
            .field("endpoints", &names)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::{fs, thread};

    use super::*;
    use crate::testing::{COUNTER, lone_node};
    use crate::{AgentId, Template};

    const CREDENTIAL: &str = "s3cr3t-token";

    /// A local API that answers 1 to callers with `CREDENTIAL`. Returns its URL and the
    /// idempotency keys it received.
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
            let mut runtime = lone_node(&path);
            runtime.add(AgentId(1), &template).unwrap();
            runtime
        };

        let mut runtime = open();
        runtime.send(AgentId(1), b"increment").unwrap();
        let calls = runtime.run().unwrap();
        gateway.call(&calls[0]).unwrap();

        // Crash after the call is made but before its result is recorded.
        let mut runtime = open();
        let calls = runtime.run().unwrap();
        let result = gateway.call(&calls[0]).unwrap();
        runtime.resume(&calls[0], &result).unwrap();
        runtime.run().unwrap();

        assert_eq!(runtime.state(AgentId(1)).unwrap()["count"], "1");
        let key = calls[0].id.to_string();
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
