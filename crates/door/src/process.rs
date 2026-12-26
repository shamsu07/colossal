//! A door's process, as its node sees it.
//!
//! The node has the port and gives each door the open socket, so another door can take the place of
//! one that died. It trusts nothing that a door says: whatever doesn't fit ends it.

use std::fmt;
use std::io::{self, Write};
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::answer::{Answer, Live};
use crate::ask::Ask;
use crate::problem::{Code, Problem};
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
    /// Every ask has a number of its own.
    Ask(u64, Box<Ask>),
    /// Nobody waits any more for what else comes of this ask.
    Leave(u64),
    /// The door said what no door of ours says, or closed its end. Nothing more is heard of it.
    Ended,
}

impl Door {
    /// Starts one that takes connections at `socket`. `hear` gets all that it says, on a thread that
    /// ends with the door.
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
    while let Ok(Some(report)) = wire::read(&mut door) {
        let heard = match (report, last) {
            (Report::Ready, None) => {
                last = Some(0);
                Heard::Ready
            }
            (Report::Ask(number, ask), Some(before)) if number > before => {
                last = Some(number);
                Heard::Ask(number, ask)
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
