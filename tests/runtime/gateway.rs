//! The gateway making an agent's calls.

use std::sync::{Arc, Mutex};
use std::thread;

use colossal::Gateway;

use super::*;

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
    let start = || open(&path, &[COUNTER]);

    let mut runtime = start();
    runtime.send(AgentId(1), b"increment").unwrap();
    let calls = runtime.run().unwrap();
    gateway.call(&calls[0]).unwrap();

    // Crash after the call is made but before its result is recorded.
    let mut runtime = start();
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
