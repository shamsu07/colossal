//! People who speak HTTP/2 in ways that no library does. They are here to the last frame, since only so
//! they can take nothing of an answer, or stop in the middle of a body.

use colossal_core::Caller;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::runtime::LocalOptions;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::spawn_local;

use crate::answer::{Answer, Json};
use crate::ask::{Ask, Question, What};
use crate::key::{Key, Secret, Signature};
use crate::name::Path;
use crate::problem::{Code, Problem};
use crate::serve::room::Room;
use crate::wire::Order;

use super::*;

/// The kinds of frames.
const DATA: u8 = 0;
const HEADERS: u8 = 1;
const SETTINGS: u8 = 4;
const PING: u8 = 6;

const END_STREAM: u8 = 1;
const ACK: u8 = 1;
const END_HEADERS: u8 = 4;

const ME: &str = "/v1/me";
const EVENTS: &str = "/v1/agents/a/events";

/// One connection over HTTP/2, on which a frame leaves only when a test says so.
struct Peer {
    stream: DuplexStream,
    key: String,
}

struct Frame {
    kind: u8,
    flags: u8,
    payload: Vec<u8>,
}

impl Peer {
    /// Lets a door serve someone who takes so much of each answer before saying that there is room
    /// for more.
    async fn new(node: &Rc<Node>, window: u32) -> Self {
        let (stream, theirs) = duplex(1 << 20);
        let connection = Rc::new(Connection {
            requests: Cell::new(0),
            idle: Cell::new(Instant::now()),
            end: Notify::new(),
        });
        let served = speak(theirs, Version::Two, node.clone(), connection.clone());
        spawn_local(async move { connection.last(served).await });
        let secret = Secret::draw().unwrap();
        let key = format!("{}{}", Key::start(Caller::FIRST), secret.reveal());
        let mut peer = Self { stream, key };
        let start = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
        peer.stream.write_all(start).await.unwrap();
        // The size that a window has at first.
        let settings = [&[0, 4], &window.to_be_bytes()[..]].concat();
        peer.write(SETTINGS, 0, 0, &settings).await;
        peer
    }

    async fn write(&mut self, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
        let length = u32::try_from(payload.len()).unwrap().to_be_bytes();
        let head = [&length[1..], &[kind, flags], &stream.to_be_bytes()].concat();
        self.stream.write_all(&head).await.unwrap();
        self.stream.write_all(payload).await.unwrap();
    }

    /// Asks for something, and says whether that was all.
    async fn ask(&mut self, stream: u32, is_get: bool, path: &str) {
        let text = |text: &str| [&[u8::try_from(text.len()).unwrap()], text.as_bytes()].concat();
        let key = format!("Bearer {}", self.key);
        // The method, "https", the path, the host and the key, by their numbers in the table of
        // RFC 7541.
        let head = [
            &[if is_get { 0x82 } else { 0x83 }, 0x87, 0x04][..],
            &text(path),
            &[0x01],
            &text("x"),
            &[0x0f, 0x08],
            &text(&key),
        ]
        .concat();
        let flags = END_HEADERS | if is_get { END_STREAM } else { 0 };
        self.write(HEADERS, flags, stream, &head).await;
    }

    /// None if the connection has ended.
    async fn read(&mut self) -> Option<Frame> {
        let mut head = [0; 9];
        self.stream.read_exact(&mut head).await.ok()?;
        let length = u32::from_be_bytes([0, head[0], head[1], head[2]]);
        let mut payload = vec![0; length.try_into().unwrap()];
        self.stream.read_exact(&mut payload).await.ok()?;
        Some(Frame {
            kind: head[3],
            flags: head[4],
            payload,
        })
    }

    /// Says for so long that it is alive, and takes whatever may come. Returns early if the
    /// connection ends.
    async fn stay(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while let Ok(Some(frame)) = tokio::time::timeout_at(end, self.read()).await {
            if frame.kind == PING && frame.flags & ACK == 0 {
                self.write(PING, ACK, 0, &frame.payload).await;
            }
        }
    }
}

/// Runs a test on a clock that jumps to whatever comes next.
fn run(test: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build_local(LocalOptions::default())
        .unwrap();
    runtime.block_on(test);
}

fn node(room: usize) -> (Rc<Node>, UnboundedReceiver<Vec<u8>>) {
    Node::new(Room::new(room))
}

/// Asks for something, lets so much of the answer come, and stays until long after the time in which some
/// of it has to be taken. Says whether the answer still takes room, and whether the connection is alive.
async fn stay(window: u32, path: &str, answer: fn(Json) -> Answer) -> (bool, bool) {
    const LONG: usize = 60_000;
    let (node, mut asks) = node(LONG);
    let mut peer = Peer::new(&node, window).await;
    peer.ask(1, true, path).await;
    asks.recv().await.unwrap();
    let long = answer(Json(vec![b' '; LONG]));
    node.hear(Order::Answer(1, long), LONG);
    peer.stay(limits::WRITE * 10).await;
    let is_kept = node.room.take(LONG).is_none();
    let is_alive = peer.stream.write_all(&[0; 9]).await.is_ok();
    (is_kept, is_alive)
}

#[test]
fn an_answer_is_gone_once_it_was_taken() {
    run(async { assert_eq!(stay(1 << 16, ME, Answer::Found).await, (false, true)) });
}

#[test]
fn an_answer_that_nobody_lets_come_is_given_up() {
    run(async { assert_eq!(stay(0, ME, Answer::Found).await, (false, false)) });
}

#[test]
fn someone_who_watches_may_hear_nothing_for_long() {
    run(async { assert_eq!(stay(1 << 20, EVENTS, Answer::Open).await, (false, true)) });
}

#[test]
fn someone_who_watches_and_lets_nothing_come_is_given_up() {
    run(async { assert_eq!(stay(0, EVENTS, Answer::Open).await, (false, false)) });
}

#[test]
fn strangers_leave_room_for_others() {
    run(async {
        const STRANGERS: usize = 100;
        /// The longest that comes in one piece.
        const START: usize = 16 << 10;
        let (node, mut asks) = node(STRANGERS * START);
        let mut stranger = Peer::new(&node, 1 << 16).await;
        for (stream, number) in (1..).step_by(2).zip(1..).take(STRANGERS) {
            stranger.ask(stream, false, "/v1/agents/a/messages").await;
            stranger.write(DATA, 0, stream, &[b' '; START]).await;
            let asked = timeout(limits::BODY / 2, asks.recv()).await;
            assert!(asked.is_ok(), "nobody asked for the key");
            node.hear(
                Order::Answer(number, Problem::denied(Code::NoKey).into()),
                0,
            );
        }
        stranger.stay(Duration::from_millis(1)).await;
        let ask = Ask {
            signature: Signature {
                caller: Caller::FIRST,
                hash: colossal_core::Digest([1; 32]),
            },
            place: Path::default(),
            what: What::Question(Question::Me),
        };
        let code = node.ask(ask, false).err().map(|problem| problem.code);
        assert_eq!(code, None::<Code>);
    });
}
