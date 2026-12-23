//! Gateway processes making agents' calls.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use colossal::{CallId, Client, Cluster, Gateways};
use rustix::net::sockopt::set_socket_send_buffer_size;
use rustix::process::{Resource, getrlimit, setrlimit};

use super::isolation::fake_worker;
use super::*;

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

/// A local API with a thread for each connection, on which `answer` replies to the request with the
/// given idempotency key. Returns its URL.
pub(super) fn api(answer: impl Fn(u128, &mut &TcpStream) + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let answer = Arc::new(answer);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            // Large replies at once can use up macOS's network memory, and it then refuses writes.
            set_socket_send_buffer_size(&stream, 64 << 10).unwrap();
            let answer = Arc::clone(&answer);
            thread::spawn(move || {
                for line in BufReader::new(&stream).lines().map_while(Result::ok) {
                    if let Some(key) = line.strip_prefix("idempotency-key: ") {
                        answer(u128::from_str_radix(key, 16).unwrap(), &mut &stream);
                    }
                }
            });
        }
    });
    url
}

/// Lets this process hold its side of the connections that a test makes.
fn raise_open_files() {
    let mut limit = getrlimit(Resource::Nofile);
    let wanted = limit.maximum.unwrap_or(1_024).min(1_024);
    if limit.current.is_some_and(|current| current < wanted) {
        limit.current = Some(wanted);
        setrlimit(Resource::Nofile, limit).unwrap();
    }
}

/// Waits until `count` is `expected`, and a little longer to see that it goes no further.
fn settles_at(count: &AtomicUsize, expected: usize) {
    let started = Instant::now();
    while count.load(Ordering::Relaxed) < expected {
        assert!(started.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(200));
    assert_eq!(count.load(Ordering::Relaxed), expected);
}

#[test]
fn a_node_uses_its_tenant_endpoint_file() {
    let dir = tempfile::tempdir().unwrap();
    let wasm = dir.path().join("counter.wasm");
    let config = dir.path().join("providers");
    fs::write(&wasm, COUNTER).unwrap();
    let (url, keys) = amount_api();
    let line = format!("1\tamount\t{url}\t{CREDENTIAL}\n");
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut command = Command::new(COLOSSAL);
    command
        .arg("node")
        .arg(dir.path().join("node"))
        .args(["1", "0", &format!("1={address}"), "--idempotent-endpoints"])
        .arg(&config)
        .arg(format!("1:1:{}", wasm.display()));

    fs::write(&config, line.repeat(2)).unwrap();
    let invalid = command.output().unwrap();
    assert!(!invalid.status.success());
    let error = String::from_utf8_lossy(&invalid.stderr);
    assert!(error.contains("line 2") && !error.contains(CREDENTIAL));
    assert!(!dir.path().join("node").exists());

    fs::write(&config, line).unwrap();
    let mut node = command.spawn().unwrap();
    let result = std::panic::catch_unwind(|| {
        let mut client = Client::new(Cluster {
            depth: 0,
            nodes: [(1, address)].into(),
        });
        // More than a partition may have out, so each that returns must make room.
        for _ in 0..300 {
            client.send(AgentId(1), b"increment").unwrap();
        }
        let started = Instant::now();
        while client
            .state(AgentId(1))
            .unwrap()
            .get("count")
            .map(String::as_str)
            != Some("300")
        {
            assert!(started.elapsed() < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(keys.lock().unwrap().len(), 300);
    });
    let _ = node.kill();
    node.wait().unwrap();
    result.unwrap();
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
    let mut gateways = Gateways::new(Path::new(COLOSSAL));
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
        "both HTTP attempts carry the same key for the server to deduplicate"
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
    let mut gateways = Gateways::new(Path::new(COLOSSAL));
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
    let mut gateways = Gateways::new(Path::new(COLOSSAL));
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

#[test]
fn duplicate_calls_keep_one_slot_while_queued_and_in_flight() {
    let keys = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&keys);
    let url = api(move |key, stream| {
        seen.lock().unwrap().push(key);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n1")
            .unwrap();
    });
    let mut gateways = Gateways::new(Path::new(COLOSSAL));
    gateways.add_endpoint(TENANT, "amount", &url, CREDENTIAL);
    let capacity = gateways.capacity();
    // One more than a tenant's slots, so the last must wait.
    for id in 1..=257 {
        let item = call(id, TENANT, b"amount");
        gateways.start(item.clone()).unwrap();
        gateways.start(item).unwrap();
    }
    assert_eq!(gateways.capacity(), capacity - 257);
    assert!(matches!(
        gateways.start(call(257, TENANT, b"other")),
        Err(Error::CallFailed(_))
    ));
    let mut received = Vec::new();
    while gateways.capacity() < capacity {
        let answers = gateways.wait().unwrap();
        assert!(!answers.is_empty());
        for (made, result) in answers {
            assert_eq!(result.unwrap(), b"1");
            received.push(made.id);
        }
    }
    received.sort_unstable();
    assert_eq!(received, (1..=257).map(CallId).collect::<Vec<_>>());
    assert_eq!(keys.lock().unwrap().len(), 257);
}

#[test]
fn undrained_failures_keep_their_slots_without_starting_a_gateway() {
    let mut gateways = Gateways::new(Path::new("./no-such-gateway"));
    let capacity = gateways.capacity();
    for id in 1..=u64::try_from(capacity).unwrap() {
        gateways.start(call(id, TENANT, b"missing")).unwrap();
    }
    assert_eq!(gateways.capacity(), 0);
    gateways.start(call(1, TENANT, b"missing")).unwrap();
    assert!(matches!(
        gateways.start(call(0, TENANT, b"missing")),
        Err(Error::Busy)
    ));
    let results = gateways.wait().unwrap();
    assert_eq!(results.len(), capacity);
    assert!(
        results
            .iter()
            .all(|(_, result)| matches!(result, Err(Error::CallFailed(_))))
    );
    assert_eq!(gateways.capacity(), capacity);
}

#[test]
fn a_failed_start_releases_the_call_slot_and_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut gateways = Gateways::new(&dir.path().join("missing"));
    gateways.add_endpoint(TENANT, "amount", "http://localhost/", CREDENTIAL);
    let capacity = gateways.capacity();
    for _ in 0..2 {
        assert!(matches!(
            gateways.start(call(1, TENANT, b"amount")),
            Err(Error::Io(_))
        ));
        assert_eq!(gateways.capacity(), capacity);
    }
}

#[test]
fn byte_limits_reject_work_before_filling_every_slot() {
    let mut gateways = Gateways::new(Path::new("./no-such-gateway"));
    let mut item = call(1, TENANT, b"missing");
    item.request.resize((8 << 20) + 1, 0);
    assert!(matches!(
        gateways.start(item.clone()),
        Err(Error::CallFailed(_))
    ));
    item.request.pop();
    for id in 1..=8 {
        item.id = CallId(id);
        gateways.start(item.clone()).unwrap();
    }
    assert!(gateways.capacity() > 0);
    assert!(matches!(
        gateways.start(call(9, TENANT, b"missing")),
        Err(Error::Busy)
    ));
    assert_eq!(gateways.wait().unwrap().len(), 8);
    gateways.start(call(9, TENANT, b"missing")).unwrap();
}

#[test]
fn oversized_results_and_redirects_cannot_become_call_successes() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr().to_ip().unwrap());
    let responder = thread::spawn(move || {
        let first = server.recv().unwrap();
        let response = tiny_http::Response::from_string(CREDENTIAL).with_status_code(302);
        first.respond(response).unwrap();
        let second = server.recv().unwrap();
        let response = tiny_http::Response::from_data(vec![1; (8 << 20) + 1]);
        second.respond(response).unwrap();
    });
    let mut gateways = Gateways::new(Path::new(COLOSSAL));
    gateways.add_endpoint(TENANT, "test", &url, CREDENTIAL);
    assert!(matches!(
        make(&mut gateways, &call(1, TENANT, b"test")),
        Err(Error::CallFailed(reason)) if reason == "refused with status 302"
    ));
    assert!(matches!(
        make(&mut gateways, &call(2, TENANT, b"test")),
        Err(Error::CallFailed(reason)) if reason == "provider response exceeds 8 MiB"
    ));
    responder.join().unwrap();
}

#[test]
fn a_call_outlasts_a_providers_passing_failures_but_not_a_refusal() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr().to_ip().unwrap());
    let responder = thread::spawn(move || {
        [500, 429, 409, 200, 404].map(|status| {
            let request = server.recv().unwrap();
            let key = request
                .headers()
                .iter()
                .find(|header| header.field.equiv("Idempotency-Key"))
                .unwrap()
                .value
                .to_string();
            let response = tiny_http::Response::from_string("1").with_status_code(status);
            request.respond(response).unwrap();
            key
        })
    });
    let mut gateways = Gateways::new(Path::new(COLOSSAL));
    gateways.add_endpoint(TENANT, "test", &url, CREDENTIAL);
    let result = make(&mut gateways, &call(1, TENANT, b"test"));
    assert_eq!(result.unwrap(), b"1");
    assert!(matches!(
        make(&mut gateways, &call(2, TENANT, b"test")),
        Err(Error::CallFailed(reason)) if reason == "refused with status 404"
    ));
    let keys = responder.join().unwrap();
    assert!(keys[..4].iter().all(|key| *key == keys[0]));
}

#[test]
fn large_replies_wait_for_room_and_all_arrive() {
    let taken = Arc::new(AtomicUsize::new(0));
    let sent = Arc::clone(&taken);
    let url = api(move |key, stream| {
        // One reply in two doesn't say how long it is.
        let head = match key % 2 {
            0 => "HTTP/1.1 200 OK\r\nContent-Length: 8388608\r\n\r\n",
            _ => "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n",
        };
        stream.write_all(head.as_bytes()).unwrap();
        let body = vec![u8::try_from(key).unwrap(); 8 << 20];
        stream.write_all(&body).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        sent.fetch_add(1, Ordering::Relaxed);
    });
    let mut gateways = Gateways::new(Path::new(COLOSSAL));
    gateways.add_endpoint(TENANT, "large", &url, CREDENTIAL);
    let capacity = gateways.capacity();
    for id in 1..=12 {
        gateways.start(call(id, TENANT, b"large")).unwrap();
    }
    // The node collects nothing yet, so the gateway holds all it takes: 64 MiB.
    settles_at(&taken, 8);
    while gateways.capacity() < capacity {
        for (made, result) in gateways.wait().unwrap() {
            let byte = u8::try_from(made.agent.0).unwrap();
            let body = result.unwrap();
            assert_eq!(body.len(), 8 << 20);
            assert!(body.iter().all(|&each| each == byte));
        }
    }
}

#[test]
fn hundreds_of_slow_calls_run_at_once_and_the_next_use_their_connections() {
    const CALLS: usize = 200;
    raise_open_files();
    let begun = AtomicUsize::new(0);
    let connections = Arc::new(Mutex::new(HashSet::new()));
    let seen = Arc::clone(&connections);
    let url = api(move |_, stream| {
        seen.lock().unwrap().insert(stream.peer_addr().unwrap());
        let started = Instant::now();
        // No call returns until as many as its round has are here.
        let round = begun.fetch_add(1, Ordering::Relaxed) / CALLS + 1;
        while begun.load(Ordering::Relaxed) < round * CALLS {
            assert!(started.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(10));
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n1")
            .unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let program = fake_worker(
        dir.path(),
        &format!(r#"ulimit -Sn 64; exec {COLOSSAL} "$@""#),
    );
    let mut gateways = Gateways::new(Path::new(&program));
    gateways.add_endpoint(TENANT, "slow", &url, CREDENTIAL);
    let capacity = gateways.capacity();
    for round in 0..2 {
        for id in 0..CALLS {
            let id = u64::try_from(round * CALLS + id).unwrap();
            gateways.start(call(id, TENANT, b"slow")).unwrap();
        }
        while gateways.capacity() < capacity {
            for (_, result) in gateways.wait().unwrap() {
                assert_eq!(result.unwrap(), b"1");
            }
        }
    }
    assert_eq!(connections.lock().unwrap().len(), CALLS);
}

#[test]
fn a_node_serves_more_connections_than_it_may_open_files_at_first() {
    let dir = tempfile::tempdir().unwrap();
    let wasm = dir.path().join("counter.wasm");
    fs::write(&wasm, COUNTER).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let mut node = Command::new("/bin/sh")
        .args(["-c", r#"ulimit -Sn 40; exec "$@""#, "sh", COLOSSAL, "node"])
        .arg(dir.path().join("node"))
        .args(["1", "0", &format!("1={address}")])
        .arg(format!("1:1:{}", wasm.display()))
        .spawn()
        .unwrap();
    let result = std::panic::catch_unwind(|| {
        let cluster = Cluster {
            depth: 0,
            nodes: [(1, address)].into(),
        };
        let mut clients: Vec<_> = (0..60).map(|_| Client::new(cluster.clone())).collect();
        for client in &mut clients {
            client.state(AgentId(1)).unwrap();
        }
    });
    let _ = node.kill();
    node.wait().unwrap();
    result.unwrap();
}

#[test]
fn a_stopped_gateways_calls_are_made_once_more_with_the_same_key() {
    let dir = tempfile::tempdir().unwrap();
    let running = dir.path().join("running");
    let program = fake_worker(
        dir.path(),
        &format!(r#"echo $$ > {}; exec {COLOSSAL} "$@""#, running.display()),
    );
    let kills = Arc::new(AtomicUsize::new(0));
    let keys = Arc::new(Mutex::new(Vec::new()));
    let (left, seen) = (Arc::clone(&kills), Arc::clone(&keys));
    let url = api(move |key, stream| {
        seen.lock().unwrap().push(key);
        if left.load(Ordering::Relaxed) > 0 {
            left.fetch_sub(1, Ordering::Relaxed);
            let gateway = fs::read_to_string(&running).unwrap();
            let kill = Command::new("kill").args(["-9", gateway.trim()]).status();
            assert!(kill.unwrap().success());
        } else {
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n1")
                .unwrap();
        }
    });
    let mut gateways = Gateways::new(Path::new(&program));
    gateways.add_endpoint(TENANT, "test", &url, CREDENTIAL);

    kills.store(1, Ordering::Relaxed);
    let result = make(&mut gateways, &call(1, TENANT, b"test"));
    assert_eq!(result.unwrap(), b"1");
    kills.store(2, Ordering::Relaxed);
    assert!(matches!(
        make(&mut gateways, &call(2, TENANT, b"test")),
        Err(Error::CallFailed(reason)) if reason == "the gateway stopped"
    ));
    assert_eq!(*keys.lock().unwrap(), [1, 1, 2, 2]);

    // The provider may have acted, so a call to a once endpoint isn't made again.
    let line = format!("1\tonce\t{url}\t{CREDENTIAL}\n");
    gateways.add_once_endpoints(&line).unwrap();
    kills.store(1, Ordering::Relaxed);
    let result = make(&mut gateways, &call(3, TENANT, b"once"));
    assert!(matches!(result, Err(Error::OutcomeUnknown)));
    let result = make(&mut gateways, &call(4, TENANT, b"once"));
    assert_eq!(result.unwrap(), b"1");
    assert_eq!(*keys.lock().unwrap(), [1, 1, 2, 2, 3, 4]);
}

#[test]
fn a_gateway_stops_with_its_node_whatever_calls_it_has() {
    let (called, calls) = mpsc::channel();
    let url = api(move |_, _| called.send(()).unwrap());
    let field = |bytes: &[u8]| [&(bytes.len() as u64).to_le_bytes(), bytes].concat();
    let endpoint = [b"test", url.as_bytes(), b"none"].map(field).concat();
    let request = [&1_u128.to_le_bytes()[..], &field(b"test")].concat();

    let mut command = Command::new(COLOSSAL);
    let command = command.arg("gateway").stdin(Stdio::piped());
    let mut gateway = command.stdout(Stdio::null()).spawn().unwrap();
    let mut node = gateway.stdin.take().unwrap();
    node.write_all(&field(&[&endpoint[..], &[0, 0]].concat()))
        .unwrap();
    node.write_all(&field(&request)).unwrap();
    calls.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(gateway.try_wait().unwrap().is_none());
    drop(node);
    let deadline = Instant::now() + Duration::from_secs(10);
    while gateway.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            gateway.kill().unwrap();
            panic!("still making its call");
        }
        thread::sleep(Duration::from_millis(10));
    }
}
