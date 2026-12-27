//! People who are slow, too many, or gone. The other end of the pipe to the node is in the tests' hands.
//!
//! So is the clock. It stands still, or else it would jump ahead while something is still on its way
//! through the system. Once a test lets it run, it jumps to the next thing that waits for a time.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use rustls::ServerConfig;
use rustls::server::ResolvesServerCertUsingSni;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream, UnixStream};
use tokio::task::{JoinHandle, spawn_blocking, spawn_local};
use tokio::time::{Instant, advance, sleep, timeout};

use colossal_core::Caller;

use crate::answer::{Answer, Json, Live, Speech};
use crate::ask::{Ask, Question, What};
use crate::key::{Key, Secret, Signature};
use crate::name::Path;
use crate::problem::{Code, Problem};
use crate::wire::{self, HEAD, Order, Report};

use super::{connection, limits, node, room};

/// A door with its node.
struct Door {
    address: std::net::SocketAddr,
    node: UnixStream,
    key: String,
    clock: Option<Clock>,
}

/// While a thread is at work, the clock doesn't jump.
struct Clock {
    stop: mpsc::Sender<()>,
    thread: JoinHandle<()>,
}

/// Runs a test on a door that has room for so many connections.
fn with_door<F: Future<Output = ()>>(connections: usize, test: impl FnOnce(Door) -> F) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build_local(tokio::runtime::LocalOptions::default())
        .unwrap();
    runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (from_node, to_node) = theirs.into_split();
        let (node, unsent) = node::Node::new(room::Room::new(limits::ROOM));
        spawn_local(node::speak(unsent, to_node));
        spawn_local(node::listen(node.clone(), from_node));
        spawn_local(connection::Connections::new(connections).accept(listener, None, node));
        let (stop, is_stopped) = mpsc::channel();
        let was_stuck = Arc::new(AtomicBool::new(false));
        let is_stuck = was_stuck.clone();
        let thread = spawn_blocking(move || {
            // If a test waits for what never comes, the clock ends that, and the test has failed.
            let stopped = is_stopped.recv_timeout(Duration::from_secs(20));
            is_stuck.store(stopped == Err(mpsc::RecvTimeoutError::Timeout), Relaxed);
        });
        let secret = Secret::draw().unwrap();
        let key = format!("{}{}", Key::start(Caller::FIRST), secret.reveal());
        let door = Door {
            address,
            node: ours,
            key,
            clock: Some(Clock { stop, thread }),
        };
        let day = Duration::from_hours(24);
        timeout(day, test(door)).await.expect("it ends");
        assert!(!was_stuck.load(Relaxed), "it waited for what never came");
    });
}

impl Door {
    async fn let_time_run(&mut self) {
        let Clock { stop, thread } = self.clock.take().unwrap();
        drop(stop);
        thread.await.unwrap();
    }

    async fn connect(&self) -> TcpStream {
        let socket = TcpSocket::new_v4().unwrap();
        // Else the system may keep all of a long answer for someone who takes none of it.
        socket.set_recv_buffer_size(64 << 10).unwrap();
        socket.connect(self.address).await.unwrap()
    }

    /// Someone who has sent this, with a key and a host.
    async fn send(&self, line: &str, rest: &str) -> TcpStream {
        let mut stream = self.connect().await;
        let key = &self.key;
        let head = format!("{line} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {key}\r\n{rest}");
        stream.write_all(head.as_bytes()).await.unwrap();
        stream
    }

    /// The next thing that the node hears.
    async fn hear(&mut self) -> Report {
        let mut head = [0; HEAD];
        self.node.read_exact(&mut head).await.unwrap();
        let mut body = vec![0; wire::body_length::<Report>(head).unwrap()];
        self.node.read_exact(&mut body).await.unwrap();
        wire::decode(&body).unwrap()
    }

    async fn asked(&mut self) -> u64 {
        match self.hear().await {
            Report::Ask(number, _) => number,
            other => panic!("{other:?}"),
        }
    }

    async fn say(&mut self, order: Order) {
        let frame = wire::encode(&order).unwrap();
        self.node.write_all(&frame).await.unwrap();
    }
}

/// All that comes until the connection ends.
async fn rest(stream: &mut TcpStream) -> String {
    let mut rest = Vec::new();
    // It may also be cut off.
    let _ = stream.read_to_end(&mut rest).await;
    String::from_utf8_lossy(&rest).into_owned()
}

async fn read(stream: &mut TcpStream, length: usize) -> String {
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes).await.unwrap();
    String::from_utf8(bytes).unwrap()
}

fn found(json: &[u8]) -> Answer {
    Answer::Found(Json(json.to_vec()))
}

/// Whether something ended after this time, and not much later.
#[track_caller]
fn assert_took(begin: Instant, time: Duration) {
    let took = begin.elapsed();
    assert!(took >= time && took < time * 2, "{took:?}");
}

#[test]
fn a_connection_that_asks_for_nothing_ends() {
    for start in ["", "GET /v1/me HTTP/1.1\r\nHost: x\r\nX-Slow: "] {
        with_door(10, async |mut door| {
            let begin = Instant::now();
            let mut stream = door.connect().await;
            stream.write_all(start.as_bytes()).await.unwrap();
            door.let_time_run().await;
            rest(&mut stream).await;
            assert_took(begin, limits::HEAD);
        });
    }
}

#[test]
fn a_handshake_has_its_time() {
    with_door(1, async |mut door| {
        let certificates = Arc::new(ResolvesServerCertUsingSni::new());
        let tls = ServerConfig::builder()
            .with_no_client_auth()
            .with_cert_resolver(certificates);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (node, _unsent) = node::Node::new(room::Room::new(0));
        let connections = connection::Connections::new(2);
        spawn_local(connections.accept(listener, Some(Arc::new(tls)), node));
        let mut slow = TcpStream::connect(address).await.unwrap();
        slow.write_all(b"\x16\x03\x01").await.unwrap();
        // The door has met both once it has ended the one that speaks no TLS.
        let mut wrong = TcpStream::connect(address).await.unwrap();
        wrong.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        rest(&mut wrong).await;
        let begin = Instant::now();
        door.let_time_run().await;
        assert_eq!(rest(&mut slow).await, "");
        assert_took(begin, limits::HANDSHAKE);
    });
}

#[test]
fn a_connection_ends_when_it_was_idle_after_an_answer() {
    with_door(10, async |mut door| {
        let mut stream = door.send("GET /v1/me", "\r\n").await;
        let number = door.asked().await;
        advance(limits::HEAD * 3).await;
        door.say(Order::Answer(number, found(b"{}"))).await;
        let answer = read(&mut stream, 12).await;
        assert_eq!(answer, "HTTP/1.1 200", "a request that waits isn't idle");
        let begin = Instant::now();
        door.let_time_run().await;
        assert!(rest(&mut stream).await.ends_with("{}"));
        assert_took(begin, limits::HEAD);
    });
}

#[test]
fn a_body_has_its_time() {
    with_door(10, async |mut door| {
        let begin = Instant::now();
        let line = "POST /v1/agents/anna/messages";
        let mut stream = door.send(line, "Content-Length: 100000\r\n\r\n").await;
        // After so much the door asks whether the key is good.
        let start = vec![b' '; limits::UNCHECKED_BYTES + 1];
        stream.write_all(&start).await.unwrap();
        let number = door.asked().await;
        door.say(Order::Answer(number, found(b"{}"))).await;
        door.let_time_run().await;
        // A byte now and then doesn't help. They end before twice the time is over, since the clock
        // jumps to the next one even if the answer is on its way.
        let (mut reading, mut writing) = stream.split();
        let drip = async {
            for _ in 0..11 {
                sleep(limits::BODY / 6).await;
                let _ = writing.write_all(b" ").await;
            }
            std::future::pending::<()>().await;
        };
        let mut answer = vec![0; 4_096];
        let length = tokio::select! {
            length = reading.read(&mut answer) => length.unwrap(),
            () = drip => unreachable!("it has no end"),
        };
        let answer = String::from_utf8_lossy(&answer[..length]);
        assert!(answer.starts_with("HTTP/1.1 408 "), "{answer}");
        assert!(answer.contains("\"too_slow\""), "{answer}");
        assert_took(begin, limits::BODY);
    });
}

const LONG: usize = 7 << 20;

/// Someone to whom a long answer is being written.
async fn slow_taker(door: &mut Door) -> TcpStream {
    let mut stream = door.send("GET /v1/me", "\r\n").await;
    let number = door.asked().await;
    door.say(Order::Answer(number, found(&vec![b' '; LONG])))
        .await;
    read(&mut stream, 12).await;
    stream
}

#[test]
fn an_answer_that_nobody_takes_is_given_up() {
    with_door(10, async |mut door| {
        let mut stream = slow_taker(&mut door).await;
        door.let_time_run().await;
        sleep(limits::WRITE * 2).await;
        assert!(rest(&mut stream).await.len() < LONG);
    });
    with_door(10, async |mut door| {
        let mut stream = slow_taker(&mut door).await;
        advance(limits::WRITE / 2).await;
        read(&mut stream, LONG).await;
    });
}

#[test]
fn one_more_connection_ends_the_one_that_was_idle_for_the_longest() {
    with_door(3, async |mut door| {
        let me = "GET /v1/me";
        let mut waits = door.send(me, "\r\n").await;
        let number = door.asked().await;
        let mut idle = Vec::new();
        for _ in 0..2 {
            advance(Duration::from_secs(1)).await;
            let mut stream = door.send(me, "\r\n").await;
            let number = door.asked().await;
            door.say(Order::Answer(number, found(b"{}"))).await;
            read(&mut stream, 12).await;
            idle.push(stream);
        }
        let mut others = Vec::new();
        for mut stream in idle {
            others.push(door.send(me, "\r\n").await);
            door.asked().await;
            assert!(rest(&mut stream).await.ends_with("{}"));
        }
        // Now all have a request under way, so there is no room.
        let mut more = door.connect().await;
        assert_eq!(rest(&mut more).await, "");
        door.say(Order::Answer(number, found(b"{}"))).await;
        assert_eq!(read(&mut waits, 12).await, "HTTP/1.1 200");
    });
}

#[test]
fn the_node_hears_when_someone_leaves() {
    with_door(10, async |mut door| {
        let line = "GET /v1/agents/anna/events";
        let watcher = door.send(line, "\r\n").await;
        let number = door.asked().await;
        door.say(Order::Answer(number, Answer::Open(Json(b"{}".to_vec()))))
            .await;
        let waiter = door
            .send(
                "GET /v1/requests/0198c5f0-0000-7000-8000-000000000001?wait=60",
                "\r\n",
            )
            .await;
        let other = door.asked().await;
        let begin = Instant::now();
        for (stream, number) in [(watcher, number), (waiter, other)] {
            drop(stream);
            let heard = door.hear().await;
            assert!(
                matches!(heard, Report::Leave(left) if left == number),
                "{heard:?}"
            );
        }
        assert!(begin.elapsed() < limits::BEAT);
    });
}

#[test]
fn a_slow_reader_loses_pieces_and_hears_the_end() {
    with_door(10, async |mut door| {
        // The reader is slow, and the clock shouldn't make it a stalled one.
        tokio::time::resume();
        let mut slow = door.send("GET /v1/agents/anna/events", "\r\n").await;
        let number = door.asked().await;
        door.say(Order::Answer(number, Answer::Open(Json(b"{}".to_vec()))))
            .await;
        // Far more than the system and the door keep for one reader.
        let pieces = 2_000_u64;
        for index in 0..pieces {
            door.say(Order::Live(number, piece(index))).await;
        }
        let whole = Json(br#"{"is":"whole"}"#.to_vec());
        door.say(Order::Answer(number, Answer::Found(whole))).await;
        // Someone else is served meanwhile.
        let _other = door.send("GET /v1/me", "\r\n").await;
        door.asked().await;
        let mut heard = String::new();
        while !heard.contains("whole") {
            let mut bytes = vec![0; 1 << 20];
            let length = slow.read(&mut bytes).await.unwrap();
            assert!(length > 0, "it ended");
            heard += &String::from_utf8_lossy(&bytes[..length]);
        }
        let texts = heard.matches("event: raw").count() as u64;
        assert!(texts > 0 && texts < pieces, "{texts}");
        assert!(heard.contains("event: missed"));
    });
}

const PIECE: usize = 16 << 10;

fn piece(index: u64) -> Live {
    use colossal_core::{
        AgentId, AgentRef, Attempt, CallName, EffectId, RecordNumber, StepNumber, TurnNumber,
    };

    let agent = AgentRef {
        id: AgentId(1),
        birth: RecordNumber(2),
    };
    let effect = EffectId {
        turn: TurnNumber(1),
        step: StepNumber(1),
        place: 0,
    };
    Live::Piece {
        attempt: Attempt {
            call: CallName { agent, effect },
            number: 1,
        },
        tool: "crm".into(),
        speech: Speech::Other,
        at: index * PIECE as u64,
        bytes: vec![b'x'; PIECE],
    }
}

fn question(hash: u8) -> Ask {
    Ask {
        signature: Signature {
            caller: Caller::FIRST,
            hash: colossal_core::Digest([hash; 32]),
        },
        place: Path::default(),
        what: What::Question(Question::Me),
    }
}

#[test]
fn one_key_gets_half_of_what_can_be_under_way() {
    let (node, _unsent) = node::Node::new(room::Room::new(limits::ROOM));
    let ask = |hash| node.ask(question(hash), false);
    let code = |hash| ask(hash).err().map(|problem| problem.code);
    let mut first: Vec<_> = (0..limits::ASKS_OF_ONE_KEY)
        .map(|_| ask(1).unwrap())
        .collect();
    assert_eq!(code(1), Some(Code::TooMany));
    let _second: Vec<_> = (0..limits::ASKS - limits::ASKS_OF_ONE_KEY)
        .map(|_| ask(2).unwrap())
        .collect();
    assert_eq!(code(3), Some(Code::Busy));
    // The node has it all the same.
    first.remove(0);
    assert_eq!(code(3), Some(Code::Busy));
    node.hear(Order::Answer(1, Problem::busy().into()), 0);
    assert_eq!(code(1), None);
}

#[test]
fn what_a_slow_node_has_not_answered_takes_room() {
    let (node, _unsent) = node::Node::new(room::Room::new(1_000));
    let mut asks = Vec::new();
    let problem = loop {
        match node.ask(question(1), false) {
            Ok(asked) => asks.push(asked),
            Err(problem) => break problem,
        }
    };
    assert_eq!(problem.code, Code::Busy);
    assert!(!asks.is_empty() && asks.len() < 100, "{}", asks.len());
    node.hear(Order::Answer(1, Problem::busy().into()), 0);
    node.ask(question(1), false).map(drop).unwrap();
}
