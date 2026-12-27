//! People who mean harm, or whose programs are broken: what they send that is too long, cut off or no
//! HTTP at all, and a door that says things that ours never would.

use std::fs;
use std::io::Write;
use std::net::TcpStream;
use std::process::Command;

use colossal_core::limits::PROGRAM;
use serde_json::json;

use crate::bench::Bench;
use crate::client::{Client, PATIENCE, answer};

/// The same door as before still answers.
fn assert_unharmed(bench: &Bench) {
    bench.client().get("/v1/agents/anna").expect(200);
}

/// What the lock keeps a door from is tested with the lock.
#[test]
fn a_door_is_locked_down_when_it_answers() {
    let bench = Bench::new(None);
    bench.client().get("/v1/me").expect(200);
    let door = bench.process().to_string();
    let is_locked = if cfg!(target_os = "linux") {
        let status = fs::read_to_string(format!("/proc/{door}/status")).unwrap();
        status.contains("Seccomp:\t2")
    } else {
        let ps = Command::new("ps")
            .args(["eww", "-o", "command=", "-p", &door])
            .output();
        String::from_utf8_lossy(&ps.unwrap().stdout).contains("COLOSSAL_LOCKED=1")
    };
    assert!(is_locked);
}

#[test]
fn a_head_that_is_too_long_is_refused() {
    let bench = Bench::new(None);
    let long = format!(
        "GET /v1/me HTTP/1.1\r\nX-Long: {}\r\n\r\n",
        "x".repeat(20_000)
    );
    let many = format!("GET /v1/me HTTP/1.1\r\n{}\r\n", "X-Many: x\r\n".repeat(100));
    let address = format!("GET /{} HTTP/1.1\r\n\r\n", "x".repeat(20_000));
    for head in [long, many, address] {
        let answer = answer(bench.address, head.as_bytes(), PATIENCE);
        assert!(answer.starts_with("HTTP/1.1 431 "), "{answer:.200}");
    }
    assert_unharmed(&bench);
}

#[test]
fn what_is_no_http_is_refused() {
    let bench = Bench::new(None);
    let hello_of_tls = b"\x16\x03\x01\x02\x00\x01\x00\x01\xfc\x03\x03";
    let two_lengths =
        b"POST /v1/agents HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello!";
    for bytes in [
        &b"\x00\x01\x02\x03\r\n\r\n"[..],
        b"hello\r\n\r\n",
        b"GET /v1/me HTTP/9.9\r\n\r\n",
        hello_of_tls,
        two_lengths,
    ] {
        let answer = answer(bench.address, &[bytes, b"\r\n\r\n"].concat(), PATIENCE);
        assert!(
            answer.is_empty() || answer.starts_with("HTTP/1.1 400 "),
            "{answer}"
        );
    }
    assert_unharmed(&bench);
}

#[test]
fn a_body_that_is_too_long_is_refused_before_it_is_read() {
    let bench = Bench::new(None);
    let program = PROGRAM + 1;
    for (method, path, length) in [
        ("POST", "/v1/agents/anna/messages", (2 << 20) + 1),
        ("PUT", "/v1/programs/long", program),
        ("POST", "/v1/agents/anna/hold", 1),
        ("GET", "/v1/me", 1),
    ] {
        let mut client = bench.client();
        let key = &bench.key;
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {key}\r\n\
             Content-Length: {length}\r\n\r\n"
        );
        client.write(head.as_bytes());
        let reply = client.reply();
        assert_eq!((reply.status, &*reply.code()), (413, "too_large"), "{path}");
    }
}

#[test]
fn a_body_of_no_known_length_is_cut_off_at_the_limit() {
    let bench = Bench::new(None);
    let mut client = bench.client();
    let key = &bench.key;
    let head = format!(
        "POST /v1/agents/anna/messages HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {key}\r\n\
         Transfer-Encoding: chunked\r\n\r\n"
    );
    client.write(head.as_bytes());
    let chunk = format!("10000\r\n{}\r\n", " ".repeat(1 << 16));
    // Just as much as may be, and then a little more.
    for _ in 0..32 {
        client.write(chunk.as_bytes());
    }
    client.write(b"1\r\n \r\n");
    let reply = client.reply();
    assert_eq!((reply.status, &*reply.code()), (413, "too_large"));
}

#[test]
fn a_stranger_can_send_little() {
    let bench = Bench::new(None);
    let wrong = format!("colossal_0_0_{}", "a".repeat(64));
    let mut client = Client::new(bench.address, "");
    // It comes from someone with a key of the right form, and they announce a message of 1 MB.
    let head = format!(
        "POST /v1/agents/anna/messages HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {wrong}\r\n\
         Content-Length: 1000000\r\n\r\n"
    );
    client.write(head.as_bytes());
    client.write(" ".repeat(17 << 10).as_bytes());
    let reply = client.reply();
    assert_eq!((reply.status, &*reply.code()), (401, "denied"));
    // Without a key nothing of it is read.
    client = Client::new(bench.address, "");
    client.write(b"PUT /v1/programs/x HTTP/1.1\r\nHost: x\r\nContent-Length: 1000000\r\n\r\n");
    assert_eq!(client.reply().status, 401);
}

#[test]
fn a_request_that_breaks_off_changes_nothing() {
    let bench = Bench::new(None);
    let key = &bench.key;
    let body = json!({"text": "hello"}).to_string();
    let length = body.len();
    let whole = format!(
        "POST /v1/agents/anna/messages HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {key}\r\n\
         Content-Length: {length}\r\n\r\n{body}"
    );
    for end in (0..whole.len()).step_by(7) {
        let mut stream = TcpStream::connect(bench.address).unwrap();
        stream.write_all(&whole.as_bytes()[..end]).unwrap();
    }
    assert_unharmed(&bench);
}

#[test]
fn requests_in_a_row_are_answered_in_their_order() {
    let bench = Bench::new(None);
    let mut client = bench.client();
    let names = ["anna", "nobody", "anna", "none"];
    for name in names {
        client.send("GET", &format!("/v1/agents/{name}"), &[], "");
    }
    for name in names {
        let status = if name == "anna" { 200 } else { 404 };
        let reply = client.reply();
        assert_eq!(reply.status, status);
        assert!(reply.body.contains(name), "{}", reply.body);
    }
}
