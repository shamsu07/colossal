//! People who mean harm, or whose programs are broken: what they send that is too long, cut off or no
//! HTTP at all, and a door that says things that ours never would.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;

use colossal_core::limits::PROGRAM;
use serde_json::json;

use crate::client::Client;
use crate::town::Town;
use crate::world::PATIENCE;

const HELLO: &str = r#"{"text": "hello", "program": "assistant"}"#;

fn town() -> Town {
    let town = Town::new();
    town.furnish();
    let path = "/v1/agents/anna/messages?wait=30";
    town.client().post(path, HELLO).expect(200);
    town
}

/// All that comes back for these bytes until the connection ends.
pub(crate) fn answer(address: SocketAddr, bytes: &[u8]) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    // It may end before all is written.
    let _ = stream.write_all(bytes);
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    String::from_utf8_lossy(&answer).into_owned()
}

/// The same door as before still answers.
fn assert_unharmed(town: &Town, door: Option<u32>) {
    let turns = town.client().get("/v1/agents/anna/turns").expect(200);
    assert_eq!(turns["items"].as_array().unwrap().len(), 1, "{turns}");
    assert_eq!(town.desk.process(), door);
}

/// What the lock keeps a door from is tested with the lock.
#[test]
fn a_door_is_locked_down_when_it_answers() {
    let town = town();
    let door = town.desk.process().unwrap().to_string();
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
    let town = town();
    let door = town.desk.process();
    let long = format!(
        "GET /v1/me HTTP/1.1\r\nX-Long: {}\r\n\r\n",
        "x".repeat(20_000)
    );
    let many = format!("GET /v1/me HTTP/1.1\r\n{}\r\n", "X-Many: x\r\n".repeat(100));
    let address = format!("GET /{} HTTP/1.1\r\n\r\n", "x".repeat(20_000));
    for head in [long, many, address] {
        let answer = answer(town.address, head.as_bytes());
        assert!(answer.starts_with("HTTP/1.1 431 "), "{answer:.200}");
    }
    assert_unharmed(&town, door);
}

#[test]
fn what_is_no_http_is_refused() {
    let town = town();
    let door = town.desk.process();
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
        let answer = answer(town.address, &[bytes, b"\r\n\r\n"].concat());
        assert!(
            answer.is_empty() || answer.starts_with("HTTP/1.1 400 "),
            "{answer}"
        );
    }
    assert_unharmed(&town, door);
}

#[test]
fn a_body_that_is_too_long_is_refused_before_it_is_read() {
    let town = town();
    let program = PROGRAM + 1;
    for (method, path, length) in [
        ("POST", "/v1/agents/anna/messages", (2 << 20) + 1),
        ("PUT", "/v1/programs/long", program),
        ("POST", "/v1/agents/anna/hold", 1),
        ("GET", "/v1/me", 1),
    ] {
        let mut client = town.client();
        let key = &town.key;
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
    let town = town();
    let mut client = town.client();
    let key = &town.key;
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
    let town = town();
    let wrong = format!("colossal_0_0_{}", "a".repeat(64));
    let mut client = Client::new(town.address, "");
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
    client = Client::new(town.address, "");
    client.write(b"PUT /v1/programs/x HTTP/1.1\r\nHost: x\r\nContent-Length: 1000000\r\n\r\n");
    assert_eq!(client.reply().status, 401);
}

#[test]
fn a_request_that_breaks_off_changes_nothing() {
    let town = town();
    let door = town.desk.process();
    let key = &town.key;
    let body = json!({"text": "hello"}).to_string();
    let length = body.len();
    let whole = format!(
        "POST /v1/agents/anna/messages HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {key}\r\n\
         Content-Length: {length}\r\n\r\n{body}"
    );
    for end in (0..whole.len()).step_by(7) {
        let mut stream = TcpStream::connect(town.address).unwrap();
        stream.write_all(&whole.as_bytes()[..end]).unwrap();
    }
    assert_unharmed(&town, door);
}

#[test]
fn requests_in_a_row_are_answered_in_their_order() {
    let town = town();
    let mut client = town.client();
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
