//! Clients watching a reply arrive before its agent has it.

use std::io::Write;
use std::net::Shutdown;
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use colossal::{Client, Preview};

use super::gateway::api;
use super::processes::Nodes;
use super::*;

const HEAD: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";

fn watch(client: &mut Client, agent: AgentId, stream: u64, from: u64) -> Preview {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(preview) = client.preview(agent, stream, from).unwrap()
            && !preview.bytes.is_empty()
        {
            return preview;
        }
        assert!(Instant::now() < deadline, "nothing came");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn a_client_watches_a_reply_arrive_and_start_over() {
    let (quiet, watched) = (AgentId(1), AgentId(2));
    let program = asker();
    let mut nodes = Nodes::prepare(0, &[(quiet, &program), (watched, &program)], 2, false);
    let (next, seen) = mpsc::channel::<()>();
    let seen = Mutex::new((seen, 0));
    let streaming = api(move |_, stream| {
        let mut seen = seen.lock().unwrap();
        seen.1 += 1;
        stream.write_all(HEAD).unwrap();
        if seen.1 == 1 {
            for piece in ["4\r\none \r\n", "4\r\ntwo \r\n"] {
                stream.write_all(piece.as_bytes()).unwrap();
                seen.0.recv().unwrap();
            }
            stream.shutdown(Shutdown::Both).unwrap();
        } else {
            stream.write_all(b"5\r\nagain\r\n").unwrap();
            seen.0.recv().unwrap();
            stream.write_all(b"0\r\n\r\n").unwrap();
        }
    });
    let (sent, arrives) = mpsc::channel();
    let plain = api(move |_, stream| {
        stream.write_all(HEAD).unwrap();
        stream.write_all(b"4\r\none \r\n").unwrap();
        sent.send(()).unwrap();
    });
    nodes.endpoints(
        "--idempotent-endpoints",
        &format!("1\ttold\t{plain}\tnone\n2\ttold\t{streaming}\tnone\tstream\n"),
    );
    let nodes = nodes.started();
    let mut client = Client::new(nodes.cluster.clone());
    assert_eq!(client.preview(watched, 0, 0).unwrap(), None);
    client.send(quiet, b"go").unwrap();
    arrives.recv_timeout(Duration::from_secs(10)).unwrap();

    client.send(watched, b"go").unwrap();
    let first = watch(&mut client, watched, 0, 0);
    assert_eq!((first.offset, &*first.bytes), (0, &b"one "[..]));
    next.send(()).unwrap();
    let second = watch(&mut client, watched, first.stream, 4);
    assert_eq!((second.offset, &*second.bytes), (4, &b"two "[..]));
    assert_eq!(second.stream, first.stream);
    next.send(()).unwrap();
    let again = watch(&mut client, watched, first.stream, 8);
    assert_eq!((again.offset, &*again.bytes), (0, &b"again"[..]));
    assert_ne!(again.stream, first.stream);
    assert!(!client.state(watched).unwrap().contains_key("told"));
    assert_eq!(client.preview(quiet, 0, 0).unwrap(), None);
    next.send(()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while client
        .state(watched)
        .unwrap()
        .get("told")
        .map(String::as_str)
        != Some("Bagain")
    {
        assert!(Instant::now() < deadline, "never told");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(client.preview(watched, 0, 0).unwrap(), None);
}
