//! The connection to the node, over which everything is asked and answered.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::rc::Rc;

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
    reports: mpsc::UnboundedSender<Vec<u8>>,
    pub(super) room: Rc<Room>,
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
    answers: mpsc::UnboundedSender<Said>,
    live: mpsc::Sender<(Live, Held)>,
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
    answers: mpsc::UnboundedReceiver<Said>,
    live: mpsc::Receiver<(Live, Held)>,
    missed: Rc<Cell<bool>>,
}

/// What comes after an [`Answer::Open`].
pub(super) enum Next {
    Live(Live),
    /// The last.
    Answer(Said),
}

impl Node {
    /// Speaks to the node at the other end until that closes it.
    pub(super) fn new(room: Rc<Room>) -> (Rc<Self>, mpsc::UnboundedReceiver<Vec<u8>>) {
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
        self.report(&Report::Ready);
    }

    pub(super) fn ask(self: &Rc<Self>, ask: Ask, follows: bool) -> Result<Asked, Problem> {
        let signature = ask.signature;
        let mut open = self.open.borrow_mut();
        if open.asks.len() >= limits::ASKS {
            return Err(Problem::busy());
        }
        let of_key = open.by_key.entry(signature).or_default();
        if *of_key >= limits::ASKS_OF_ONE_KEY {
            let message = "this key has too many requests under way";
            return Err(Problem::new(Code::TooMany, message));
        }
        *of_key += 1;
        open.last += 1;
        let number = open.last;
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
        self.report(&Report::Ask(number, Box::new(ask)));
        Ok(Asked {
            number,
            node: self.clone(),
            answers: heard,
            live: pieces,
            missed,
        })
    }

    fn report(&self, report: &Report) {
        let frame = wire::encode(report).expect("bodies are shorter than frames may be");
        // If the node is gone, `listen` finds out.
        let _ = self.reports.send(frame);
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
                    Problem::busy().into()
                };
                // Whoever asked may just have left.
                let _ = asker.answers.send(Said { answer, held });
                if !goes_on {
                    open.remove(number);
                }
            }
            Order::Live(number, live) => {
                let Some(asker) = open.asks.get(&number) else {
                    return;
                };
                let held = self.room.take(bytes);
                let is_told = held.is_some_and(|held| asker.live.try_send((live, held)).is_ok());
                if !is_told {
                    asker.missed.set(true);
                }
            }
            // Only the first order is one.
            Order::Begin(_) => {}
        }
    }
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
        let gone = || Said {
            answer: Problem::ask_again().into(),
            held: None,
        };
        self.answers.recv().await.unwrap_or_else(gone)
    }

    /// Whatever was said first comes first. Then `held` can go, since the next copy is in the
    /// connection's hands.
    pub(super) async fn next(&mut self) -> Next {
        tokio::select! {
            biased;
            Some((live, _held)) = self.live.recv() => Next::Live(live),
            said = self.answers.recv() => Next::Answer(said.unwrap_or_else(|| Said {
                answer: Problem::ask_again().into(),
                held: None,
            })),
        }
    }

    /// Whether something was lost since this was last asked.
    pub(super) fn has_missed(&self) -> bool {
        self.missed.take()
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        if self.node.open.borrow_mut().remove(self.number) {
            self.node.report(&Report::Leave(self.number));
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
