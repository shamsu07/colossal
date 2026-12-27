//! What a door costs, in front of a node that answers at once. `docs/measurements.md` has the
//! numbers.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use colossal_door::Identity;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::bench::Bench;
use crate::client::{Client, wait_until};
use crate::tls;

const PATH: &str = "/v1/agents/anna/messages";
const MESSAGE: &str = r#"{"text": "How are you today?"}"#;
const DONE: &str = r#"{"id":"019b5c4e-7d3a-7000-8000-000000000000","record":7}"#;
const CONNECTIONS: usize = 10_000;

/// How long each of `rounds` messages took that each of `clients` sent one after the other.
fn rounds(address: SocketAddr, key: &str, clients: usize, rounds: usize) -> Vec<Duration> {
    let clients = (0..clients).map(|_| {
        let mut client = Client::new(address, key);
        thread::spawn(move || {
            let round = |_| {
                let start = Instant::now();
                assert_eq!(client.post(PATH, MESSAGE).status, 202);
                start.elapsed()
            };
            (0..rounds).map(round).collect::<Vec<_>>()
        })
    });
    let clients: Vec<_> = clients.collect();
    let times = clients.into_iter().flat_map(|it| it.join().unwrap());
    let mut times: Vec<_> = times.collect();
    times.sort();
    times
}

/// Answers as a door does and does nothing else, which shows what the system and the client take.
fn echo() -> SocketAddr {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let answer = format!(
        "HTTP/1.1 202 Accepted\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{DONE}",
        DONE.len()
    );
    thread::spawn(move || {
        for stream in socket.incoming() {
            let mut stream = stream.unwrap();
            stream.set_nodelay(true).unwrap();
            let answer = answer.clone();
            thread::spawn(move || {
                let mut request = [0; 1024];
                // Each request is written at once, and so read at once.
                while stream.read(&mut request).is_ok_and(|length| length > 0) {
                    stream.write_all(answer.as_bytes()).unwrap();
                }
            });
        }
    });
    address
}

#[test]
#[ignore = "a measurement"]
fn cost_of_a_small_message() {
    let bench = Bench::new(None);
    let echo = echo();
    rounds(bench.address, &bench.key, 1, 5_000);
    for clients in [1, 8, 64] {
        for (name, address) in [("nothing", echo), ("a door", bench.address)] {
            let start = Instant::now();
            let times = rounds(address, &bench.key, clients, 80_000 / clients);
            let rate = times.len() as u128 * 1_000 / start.elapsed().as_millis();
            let (median, late) = (times[times.len() / 2], times[times.len() * 99 / 100]);
            println!("{clients} clients, {name}: {median:?}, p99 {late:?}, {rate}/s");
        }
    }
}

fn trust(identity: &Identity) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    let certificate = CertificateDer::from_pem_slice(identity.certificates.as_bytes());
    roots.add(certificate.unwrap()).unwrap();
    let config = ClientConfig::builder().with_root_certificates(roots);
    Arc::new(config.with_no_client_auth())
}

/// Opens a connection and asks this over it.
fn connect(address: SocketAddr, tls: Option<&Arc<ClientConfig>>, request: &str) -> Box<dyn Write> {
    let stream = TcpStream::connect(address).unwrap();
    let mut stream: Box<dyn Write> = match tls {
        None => Box::new(stream),
        Some(config) => {
            let name = ServerName::try_from("localhost").unwrap();
            let connection = ClientConnection::new(config.clone(), name).unwrap();
            Box::new(StreamOwned::new(connection, stream))
        }
    };
    stream.write_all(request.as_bytes()).unwrap();
    stream.flush().unwrap();
    stream
}

/// Opens so many connections that each wait for a reply, and prints what the door takes for one.
fn wait_at(bench: &Bench, tls: Option<&Arc<ClientConfig>>) {
    let request = format!(
        "POST {PATH}?wait=60 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\n\
         Content-Length: {}\r\n\r\n{MESSAGE}",
        bench.key,
        MESSAGE.len()
    );
    let mut open = Vec::new();
    let mut open_up_to = |count| {
        open.resize_with(count, || connect(bench.address, tls, &request));
        wait_until(|| bench.waiting.load(Ordering::Relaxed) == count);
        bench.memory()
    };
    let few = open_up_to(100);
    let start = Instant::now();
    let many = open_up_to(CONNECTIONS);
    let took = start.elapsed();
    let each = (many - few) * 1024 / (CONNECTIONS as u64 - 100);
    println!("{each} bytes each, {many} KB in all, open after {took:?}");
}

// On macOS half a minute has to pass between these, until the system gives the ports back.
#[test]
#[ignore = "a measurement"]
fn cost_of_waiting_without_tls() {
    wait_at(&Bench::new(None), None);
}

#[test]
#[ignore = "a measurement"]
fn cost_of_waiting_over_tls() {
    let folder = tempfile::tempdir().unwrap();
    let identity = tls::identity(folder.path());
    let trust = trust(&identity);
    wait_at(&Bench::new(Some(identity)), Some(&trust));
}
