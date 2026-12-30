//! A door's process, as its node sees it.
//!
//! The node has the port and gives each door the open socket, so another door can take the place of
//! one that died. It trusts nothing that a door says: whatever doesn't fit ends it.

use std::fmt;
use std::io::{self, Write};
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::answer::{Answer, Live};
use crate::ask::Ask;
use crate::problem::{Code, Problem};
use crate::serve::limits;
use crate::wire::{self, Identity, Order, Report};

/// A door that takes nothing for so long is broken. It never waits for people itself.
const PATIENCE: Duration = Duration::from_secs(10);

pub struct Door {
    child: Child,
    node: UnixStream,
}

/// What a node hears of its door.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// It lets people in.
    Ready,
    Ask {
        /// Every ask has one of its own.
        number: u64,
        ask: Box<Ask>,
        /// How long it was on the way here, which is about what it takes in memory.
        bytes: usize,
    },
    /// Nobody waits any more for what else comes of this ask.
    Leave(u64),
    /// The door said what no door of ours says, or closed its end. Nothing more is heard of it.
    Ended,
}

impl Door {
    /// The most asks that a door of ours has open: without an answer, or with an [`Answer::Open`]
    /// that it asked for.
    pub const ASKS: usize = limits::ASKS;
    /// The most bytes of asks without any answer that a door of ours has.
    pub const BYTES: usize = limits::ROOM;

    /// Starts one that takes connections at `socket`. `hear` gets all that it says, on a thread that
    /// ends with the door. Nothing more is read of the door until it returns.
    pub fn start(
        program: &Path,
        socket: &TcpListener,
        identity: Option<Identity>,
        hear: impl FnMut(Heard) + Send + 'static,
    ) -> io::Result<Self> {
        let (node, door) = UnixStream::pair()?;
        node.set_write_timeout(Some(PATIENCE))?;
        let said = node.try_clone()?;
        let child = Command::new(program)
            .env_clear()
            // Ctrl-C at the node's terminal is not for the door, which its people still need.
            .process_group(0)
            .stdin(OwnedFd::from(door))
            .stdout(OwnedFd::from(socket.try_clone()?))
            .stderr(Stdio::null())
            .spawn()?;
        let mut door = Self { child, node };
        door.send(&Order::Begin(identity))?;
        thread::Builder::new()
            .name("door".to_owned())
            .spawn(move || listen(said, hear))?;
        Ok(door)
    }

    /// Fails if the door is gone or takes nothing any more. Start another one then.
    pub fn answer(&mut self, number: u64, answer: Answer) -> io::Result<()> {
        self.send(&Order::Answer(number, answer))
    }

    pub fn tell(&mut self, number: u64, live: Live) -> io::Result<()> {
        self.send(&Order::Live(number, live))
    }

    fn send(&mut self, order: &Order) -> io::Result<()> {
        let frame = match (wire::encode(order), order) {
            (Some(frame), _) => frame,
            (None, Order::Answer(number, _)) => {
                let problem = Problem::new(Code::TooLarge, "the answer is over 8 MB");
                let answer = Order::Answer(*number, problem.into());
                wire::encode(&answer).expect("a sentence is short")
            }
            // Whoever watches gets the whole answer in the end.
            (None, Order::Live(..)) => return Ok(()),
            (None, Order::Begin(_)) => {
                let error = "the door's certificates are over 8 MB";
                return Err(io::Error::new(io::ErrorKind::InvalidInput, error));
            }
        };
        self.node.write_all(&frame)
    }

    /// The number of its process.
    pub fn id(&self) -> u32 {
        self.child.id()
    }
}

/// Reads until the door ends or says something wrong.
fn listen(mut door: UnixStream, mut hear: impl FnMut(Heard)) {
    let mut last = None;
    while let Ok(Some(body)) = wire::read_body::<Report>(&mut door)
        && let Ok(report) = wire::decode(&body)
    {
        let bytes = body.len();
        drop(body);
        let heard = match (report, last) {
            (Report::Ready, None) => {
                last = Some(0);
                Heard::Ready
            }
            (Report::Ask(number, ask), Some(before)) if number > before => {
                last = Some(number);
                Heard::Ask { number, ask, bytes }
            }
            (Report::Leave(number), Some(before)) if number <= before => Heard::Leave(number),
            (Report::Ready | Report::Ask(..) | Report::Leave(_), _) => break,
        };
        hear(heard);
    }
    hear(Heard::Ended);
}

impl Drop for Door {
    fn drop(&mut self) {
        // It fails only if the process has ended and nobody has asked yet.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl fmt::Debug for Door {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Door")
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use colossal_core::{Caller, Digest};

    use crate::ask::{Question, What};
    use crate::key::Signature;
    use crate::name::Path;

    use super::*;

    fn ask(number: u64) -> Report {
        let ask = Ask {
            signature: Signature {
                caller: Caller::FIRST,
                hash: Digest([1; 32]),
            },
            place: Path::default(),
            what: What::Question(Question::Me),
        };
        Report::Ask(number, Box::new(ask))
    }

    /// The numbers of what a node hears of a door that says this, until it hears no more of it.
    fn hear(said: &[u8]) -> Vec<u64> {
        let (mut door, node) = UnixStream::pair().unwrap();
        let (heard, all) = channel();
        let listener = thread::spawn(move || listen(node, move |it| heard.send(it).unwrap()));
        door.write_all(said).unwrap();
        drop(door);
        listener.join().unwrap();
        let mut all: Vec<Heard> = all.iter().collect();
        assert_eq!(all.pop(), Some(Heard::Ended));
        let numbers = all.into_iter().map(|heard| match heard {
            Heard::Ready => 0,
            Heard::Ask { number, .. } | Heard::Leave(number) => number,
            Heard::Ended => panic!("it ends once"),
        });
        numbers.collect()
    }

    fn frames(reports: &[Report]) -> Vec<u8> {
        let frames = reports.iter().map(|report| wire::encode(report).unwrap());
        frames.collect::<Vec<_>>().concat()
    }

    #[test]
    fn a_door_that_says_what_ours_never_would_is_heard_no_more() {
        let good = [Report::Ready, ask(1), ask(3), Report::Leave(1)];
        assert_eq!(hear(&frames(&good)), [0, 1, 3, 1]);
        // One that isn't ready, one that is ready twice, a number used twice, and one never used.
        for (wrong, before) in [
            (vec![ask(1), ask(2)], vec![]),
            (vec![Report::Ready, Report::Ready, ask(1)], vec![0]),
            (vec![Report::Ready, ask(2), ask(2), ask(3)], vec![0, 2]),
            (vec![Report::Ready, ask(2), ask(1), ask(3)], vec![0, 2]),
            (vec![Report::Ready, Report::Leave(1), ask(1)], vec![0]),
        ] {
            assert_eq!(hear(&frames(&wrong)), before);
        }
    }

    #[test]
    fn a_door_that_says_nonsense_is_heard_no_more() {
        let ready = frames(&[Report::Ready]);
        let rest = frames(&[ask(1)]);
        for nonsense in [
            &u32::MAX.to_le_bytes()[..],
            &[3, 0, 0, 0, 255, 255, 255],
            &[0, 0, 0, 0],
            &rest[..rest.len() - 1],
        ] {
            assert_eq!(
                hear(&[&ready, nonsense, &rest].concat()),
                [0],
                "{nonsense:?}"
            );
        }
    }
}
