//! Gateway processes making agents' calls.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use colossal::{CallId, Gateways};

use super::*;

const GATEWAY: &str = env!("CARGO_BIN_EXE_colossal");
const CREDENTIAL: &str = "s3cr3t-token";

/// A local API that answers 1 to callers with `CREDENTIAL`. Returns its URL and the
/// idempotency keys it received. The URL names the host, so a gateway resolves it as it would a
/// real API's.
fn amount_api() -> (String, Arc<Mutex<Vec<String>>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let url = format!("http://localhost:{port}/amount");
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

/// Makes `call` and waits for its result.
fn make(gateways: &mut Gateways, call: &Call) -> colossal::Result<Vec<u8>> {
    gateways.start(call.clone()).unwrap();
    loop {
        for (made, result) in gateways.wait().unwrap() {
            if made.id == call.id {
                return result;
            }
        }
    }
}

fn call(id: u64, tenant: TenantId, request: &[u8]) -> Call {
    Call {
        agent: AgentId(id),
        tenant,
        id: CallId(id.into()),
        request: request.to_vec(),
    }
}

#[test]
fn call_made_again_after_a_crash_keeps_its_id() {
    let (url, keys) = amount_api();
    let mut gateways = Gateways::new(Path::new(GATEWAY));
    gateways.add_endpoint(TENANT, "amount", &url, CREDENTIAL);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal");
    let start = || open(&path, &[COUNTER]);

    let mut runtime = start();
    runtime.send(AgentId(1), b"increment").unwrap();
    let calls = runtime.run().unwrap();
    make(&mut gateways, &calls[0]).unwrap();

    // Crash after the call is made but before its result is recorded.
    drop(runtime);
    let mut runtime = start();
    let calls = runtime.run().unwrap();
    let result = make(&mut gateways, &calls[0]).unwrap();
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

#[test]
fn a_slow_call_holds_up_no_other() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr().to_ip().unwrap());
    let (release, released) = mpsc::channel::<()>();
    thread::spawn(move || {
        let mut released = Some(released);
        for request in server.incoming_requests() {
            if request.url() == "/slow"
                && let Some(released) = released.take()
            {
                thread::spawn(move || {
                    // Until the test drops `release`.
                    let _ = released.recv();
                    let slow = tiny_http::Response::from_string("slow");
                    request.respond(slow).unwrap();
                });
            } else {
                request
                    .respond(tiny_http::Response::from_string("fast"))
                    .unwrap();
            }
        }
    });
    let mut gateways = Gateways::new(Path::new(GATEWAY));
    gateways.add_endpoint(TENANT, "slow", &format!("{url}/slow"), CREDENTIAL);
    gateways.add_endpoint(TENANT, "fast", &format!("{url}/fast"), CREDENTIAL);

    gateways.start(call(1, TENANT, b"slow")).unwrap();
    assert_eq!(
        make(&mut gateways, &call(2, TENANT, b"fast")).unwrap(),
        b"fast"
    );
    drop(release);
    assert_eq!(
        make(&mut gateways, &call(1, TENANT, b"slow")).unwrap(),
        b"slow"
    );
}

#[test]
fn a_tenants_gateway_holds_only_its_endpoints() {
    let (url, keys) = amount_api();
    let mut gateways = Gateways::new(Path::new(GATEWAY));
    gateways.add_endpoint(TENANT, "amount", &url, CREDENTIAL);

    let other = TenantId(TENANT.0 + 1);
    assert!(matches!(
        make(&mut gateways, &call(1, other, b"amount")),
        Err(Error::CallFailed(_))
    ));
    assert_eq!(
        make(&mut gateways, &call(2, TENANT, b"amount")).unwrap(),
        b"1"
    );
    assert_eq!(
        keys.lock().unwrap().len(),
        1,
        "only the owner's call went out"
    );
}
