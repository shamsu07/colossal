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
    reports: mpsc::UnboundedSender<Unsent>,
    pub(super) room: Arc<Room>,
}

/// A frame for the node, with the room that it takes until it is written.
pub(super) struct Unsent {
    frame: Vec<u8>,
    _held: Option<Held>,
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
    pub(super) fn new(room: Arc<Room>) -> (Rc<Self>, mpsc::UnboundedReceiver<Unsent>) {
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
        self.send(encode(&Report::Ready), None);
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
        // The node may be slow to read, and then this waits here.
        let held = self.room.take(frame.len()).ok_or_else(Problem::busy)?;
        *open.by_key.entry(signature).or_default() += 1;
        let (answers, heard) = mpsc::unbounded_channel();
        let (live, pieces) = mpsc::channel(limits::PIECES);
        let missed = Rc::new(Cell::new(false));
        let asker = Asker {
            signature,
            follows,
            answers,
            live,
            missed: missed.clone(),
        };
        open.asks.insert(number, asker);
        drop(open);
        self.send(frame, Some(held));
        Ok(Asked {
            number,
            node: self.clone(),
            answers: heard,
            live: pieces,
            missed,
        })
    }

    fn send(&self, frame: Vec<u8>, held: Option<Held>) {
        // If the node is gone, `listen` finds out.
        let _ = self.reports.send(Unsent { frame, _held: held });
    }

    fn hear(&self, order: Order, bytes: usize) {
        let mut open = self.open.borrow_mut();
        match order {
            Order::Answer(number, answer) => {
                let Some(asker) = open.asks.get(&number) else {
                    return;
                };
                let goes_on = asker.follows && matches!(answer, Answer::Open(_));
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
    fn remove(&mut self, number: u64) -> bool {
        let Some(asker) = self.asks.remove(&number) else {
            return false;
        };
        if let Some(count) = self.by_key.get_mut(&asker.signature) {
            *count -= 1;
            if *count == 0 {
                self.by_key.remove(&asker.signature);
            }
        }
        true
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
        if self.node.open.borrow_mut().remove(self.number) {
            self.node.send(encode(&Report::Leave(self.number)), None);
        }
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
    mut unsent: mpsc::UnboundedReceiver<Unsent>,
    mut stream: OwnedWriteHalf,
) -> io::Result<()> {
    while let Some(unsent) = unsent.recv().await {
        stream.write_all(&unsent.frame).await?;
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

    #[test]
    fn a_change_whose_answer_has_no_room_may_have_been_made() {
        let (node, _unsent) = Node::new(Room::new(1_000));
        let ask = Ask {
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
        };
        let mut asked = node.ask(ask, false).unwrap();
        let done = Answer::Found(Json(b"{}".to_vec()));
        node.hear(Order::Answer(asked.number, done), 1_001);
        let Answer::Problem(problem) = asked.answers.try_recv().unwrap().answer else {
            panic!("there was no room for it");
        };
        assert_eq!(problem.code, Code::AskAgain);
    }
}
