//! The connection to the node, over which everything is asked and answered.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::rc::Rc;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;

use crate::answer::{Answer, Live};
use crate::ask::Ask;
use crate::key::Signature;
use crate::problem::{Code, Problem};
use crate::wire::{self, HEAD, Order, Report};

use super::limits;
use super::room::{Held, Room};

pub(super) struct Node {
    open: RefCell<Open>,
    /// Frames that aren't written yet.
    reports: mpsc::UnboundedSender<Vec<u8>>,
    pub(super) room: Arc<Room>,
}

#[derive(Default)]
struct Open {
    /// The number of the last ask.
    last: u64,
    asks: HashMap<u64, Asker>,
    by_key: HashMap<Signature, usize>,
}

struct Asker {
    signature: Signature,
    /// Whether more comes after an [`Answer::Open`].
    follows: bool,
    /// The room for what was asked, which the node has until its first answer. It ends a door that
    /// lets it have more, so this is kept even if nobody waits any more.
    unanswered: Option<Held>,
    has_left: bool,
    // These set aside 32 places before anything is said, so they hold boxes.
    answers: mpsc::UnboundedSender<Box<Said>>,
    live: mpsc::Sender<Box<(Live, Held)>>,
    missed: Rc<Cell<bool>>,
}

/// An answer, with the room that it takes.
pub(super) struct Said {
    pub(super) answer: Answer,
    pub(super) held: Option<Held>,
}

/// Someone's ask. Once it is dropped, the node hears that nobody waits for more.
pub(super) struct Asked {
    number: u64,
    node: Rc<Node>,
    answers: mpsc::UnboundedReceiver<Box<Said>>,
    live: mpsc::Receiver<Box<(Live, Held)>>,
    missed: Rc<Cell<bool>>,
}

/// What comes after an [`Answer::Open`].
pub(super) enum Next {
    Live(Live, Held),
    /// The last.
    Answer(Said),
}

impl Node {
    /// Speaks to the node at the other end until that closes it.
    pub(super) fn new(room: Arc<Room>) -> (Rc<Self>, mpsc::UnboundedReceiver<Vec<u8>>) {
        let (reports, unsent) = mpsc::unbounded_channel();
        let open = RefCell::default();
        (
            Rc::new(Self {
                open,
                reports,
                room,
            }),
            unsent,
        )
    }

    pub(super) fn ready(&self) {
        self.send(encode(&Report::Ready));
    }

    pub(super) fn ask(self: &Rc<Self>, ask: Ask, follows: bool) -> Result<Asked, Problem> {
        let signature = ask.signature;
        let mut open = self.open.borrow_mut();
        if open.asks.len() >= limits::ASKS {
            return Err(Problem::busy());
        }
        let of_key = open.by_key.get(&signature).copied();
        if of_key.unwrap_or_default() >= limits::ASKS_OF_ONE_KEY {
            let message = "this key has too many requests under way";
            return Err(Problem::new(Code::TooMany, message));
        }
        open.last += 1;
        let number = open.last;
        let frame = encode(&Report::Ask(number, Box::new(ask)));
        let unanswered = self.room.take(frame.len()).ok_or_else(Problem::busy)?;
        *open.by_key.entry(signature).or_default() += 1;
        let (answers, heard) = mpsc::unbounded_channel();
        let (live, pieces) = mpsc::channel(limits::PIECES);
        let missed = Rc::new(Cell::new(false));
        let asker = Asker {
            signature,
            follows,
            unanswered: Some(unanswered),
            has_left: false,
            answers,
            live,
            missed: missed.clone(),
        };
        open.asks.insert(number, asker);
        drop(open);
        self.send(frame);
        Ok(Asked {
            number,
            node: self.clone(),
            answers: heard,
            live: pieces,
            missed,
        })
    }

    fn send(&self, frame: Vec<u8>) {
        // If the node is gone, `listen` finds out.
        let _ = self.reports.send(frame);
    }

    pub(super) fn hear(&self, order: Order, bytes: usize) {
        let mut open = self.open.borrow_mut();
        match order {
            Order::Answer(number, answer) => {
                let Some(asker) = open.asks.get_mut(&number) else {
                    return;
                };
                asker.unanswered = None;
                let is_open = matches!(answer, Answer::Open(_));
                let goes_on = is_open && asker.follows && !asker.has_left;
                let held = self.room.take(bytes);
                let answer = if held.is_some() {
                    answer
                } else {
                    // What was asked for may be done, so nobody may hear that it isn't.
                    Problem::ask_again().into()
                };
                // Whoever asked may just have left.
                let _ = asker.answers.send(Box::new(Said { answer, held }));
                if !goes_on {
                    open.remove(number);
                }
            }
            Order::Live(number, live) => {
                let Some(asker) = open.asks.get(&number) else {
                    return;
                };
                let held = self.room.take(bytes);
                let is_told =
                    held.is_some_and(|held| asker.live.try_send(Box::new((live, held))).is_ok());
                if !is_told {
                    asker.missed.set(true);
                }
            }
            // Only the first order is one.
            Order::Begin(_) => {}
        }
    }
}

fn encode(report: &Report) -> Vec<u8> {
    wire::encode(report).expect("bodies are shorter than frames may be")
}

impl Open {
    fn remove(&mut self, number: u64) {
        let Some(asker) = self.asks.remove(&number) else {
            return;
        };
        if let Some(count) = self.by_key.get_mut(&asker.signature) {
            *count -= 1;
            if *count == 0 {
                self.by_key.remove(&asker.signature);
            }
        }
    }
}

impl Asked {
    pub(super) async fn answer(&mut self) -> Said {
        said_or_gone(self.answers.recv().await)
    }

    /// Whatever was said first comes first.
    pub(super) async fn next(&mut self) -> Next {
        tokio::select! {
            biased;
            Some(piece) = self.live.recv() => {
                let (live, held) = *piece;
                Next::Live(live, held)
            }
            said = self.answers.recv() => Next::Answer(said_or_gone(said)),
        }
    }

    /// Whether something was lost since this was last asked.
    pub(super) fn has_missed(&self) -> bool {
        self.missed.take()
    }
}

/// An answer, or word that the node is gone.
fn said_or_gone(said: Option<Box<Said>>) -> Said {
    let gone = || Said {
        answer: Problem::ask_again().into(),
        held: None,
    };
    said.map_or_else(gone, |said| *said)
}

impl Drop for Asked {
    fn drop(&mut self) {
        let mut open = self.node.open.borrow_mut();
        let Some(asker) = open.asks.get_mut(&self.number) else {
            return;
        };
        asker.has_left = true;
        if asker.unanswered.is_none() {
            open.remove(self.number);
        }
        self.node.send(encode(&Report::Leave(self.number)));
    }
}

/// Hears the node until it closes the connection.
pub(super) async fn listen(node: Rc<Node>, mut stream: OwnedReadHalf) -> io::Result<()> {
    loop {
        let mut head = [0; HEAD];
        stream.read_exact(&mut head).await?;
        let mut body = vec![0; wire::body_length::<Order>(head)?];
        stream.read_exact(&mut body).await?;
        node.hear(wire::decode(&body)?, body.len());
    }
}

/// Passes on what is said to the node.
pub(super) async fn speak(
    mut unsent: mpsc::UnboundedReceiver<Vec<u8>>,
    mut stream: OwnedWriteHalf,
) -> io::Result<()> {
    while let Some(frame) = unsent.recv().await {
        stream.write_all(&frame).await?;
    }
    Ok(())
}

pub(super) fn split(
    node: std::os::unix::net::UnixStream,
) -> io::Result<(OwnedReadHalf, OwnedWriteHalf)> {
    node.set_nonblocking(true)?;
    Ok(UnixStream::from_std(node)?.into_split())
}

#[cfg(test)]
mod tests {
    use colossal_core::{Caller, Digest, Time};

    use crate::answer::Json;
    use crate::ask::{Change, How, What};
    use crate::name::{Path, RequestName};

    use super::*;

    fn look() -> Ask {
        Ask {
            signature: Signature {
                caller: Caller::FIRST,
                hash: Digest([1; 32]),
            },
            place: Path::default(),
            what: What::Change {
                id: RequestName::new(Time(5), 7),
                change: Change::Look,
                how: How::Make,
            },
        }
    }

    #[test]
    fn a_change_whose_answer_has_no_room_may_have_been_made() {
        let (node, _unsent) = Node::new(Room::new(1_000));
        let mut asked = node.ask(look(), false).unwrap();
        let done = Answer::Found(Json(b"{}".to_vec()));
        node.hear(Order::Answer(asked.number, done), 1_001);
        let Answer::Problem(problem) = asked.answers.try_recv().unwrap().answer else {
            panic!("there was no room for it");
        };
        assert_eq!(problem.code, Code::AskAgain);
    }

    fn accept(node: &Node, number: u64) {
        let accepted = Answer::Open(Json(Vec::new()));
        node.hear(Order::Answer(number, accepted), 0);
    }

    #[test]
    fn what_the_node_has_takes_room_until_it_answers_even_if_nobody_waits() {
        let bytes = encode(&Report::Ask(1, Box::new(look()))).len();
        for follows in [false, true] {
            let (node, _unsent) = Node::new(Room::new(bytes));
            let number = node.ask(look(), follows).unwrap().number;
            assert!(node.ask(look(), follows).is_err());
            accept(&node, number);
            assert!(node.room.take(bytes).is_some());
            let open = node.open.borrow();
            assert!(open.asks.is_empty() && open.by_key.is_empty());
        }
    }

    #[test]
    fn whoever_follows_takes_no_room_and_is_forgotten_once_they_leave() {
        let (node, _unsent) = Node::new(Room::new(1_000));
        let asked = node.ask(look(), true).unwrap();
        assert!(node.room.take(1_000).is_none());
        accept(&node, asked.number);
        assert!(node.room.take(1_000).is_some());
        assert_eq!(node.open.borrow().asks.len(), 1);
        drop(asked);
        assert!(node.open.borrow().asks.is_empty());
    }
}
