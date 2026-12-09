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
