//! The node's half of the door: finds out who asks and whether they may, looks things up, hands
//! changes to the node, and keeps those who wait.
//!
//! It is a thread of its own, which asks the server through a [`Handle`] and never makes it wait. What
//! runs in the server's loop reads little of the rows at a time.

use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};
use std::{panic, thread};

use colossal_core::{Build, Caller, RequestId, Rows};
use colossal_door::view::Cluster;
use colossal_door::{
    About, Answer, Heard, How, Identity, Json, Problem, RequestName, Room, Signature,
};
use colossal_node::Submission;

use super::handle::Handle;
use super::{Error, Result};

mod agents;
mod changes;
#[cfg(test)]
mod cost;
mod doorway;
mod dry;
mod followers;
mod keeper;
mod looks;
mod pages;
mod places;
mod questions;
mod readers;
mod shares;
mod stuck;
#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
mod versions;
mod visitor;
mod why;

use changes::{Then, Wanted};
use doorway::Setup;
use followers::{AskId, Audience, Follower, Piece, Search};
use keeper::Keeper;
use looks::Look;
use shares::Share;
use visitor::Visitor;
pub(super) use visitor::path_to;

/// The way in for people and programs (`docs/http.md`).
#[derive(Clone, Debug)]
pub struct Door {
    /// The `door` program.
    pub program: PathBuf,
    /// Where it takes connections.
    pub address: SocketAddr,
    /// Without one, everything goes unencrypted, keys too. So whatever stands in front of the door
    /// has to do it then.
    pub identity: Option<Identity>,
}

/// The bytes of pieces that wait until the desk has told them. Beyond that they are lost, and those
/// who listen hear it.
const PIECES: usize = 16 << 20;

/// How long the door of a machine that died may take to end.
const OLD_DOOR: Duration = Duration::from_secs(5);

/// Tells the desk something, from any thread.
#[derive(Clone)]
struct Post(Sender<News>);

enum News {
    Door(u64, Heard),
    /// What the engine makes of a program, or what is wrong with it.
    Prepared(AskId, Box<Submission>, Accepted, Result<Build, Problem>),
    Submitted(AskId, Accepted, colossal_node::Answer),
    Settled(Caller, RequestId),
    Piece(Piece),
    /// A read is back.
    Found(Found),
    Counted(AskId, Cluster),
    Stop,
}

/// What reading the rows brought. None if nobody can say now.
enum Found {
    Reaction(AskId, Option<Met>, Reaction),
    Audience(Search, Option<Audience>),
    Look(AskId, Option<Look>),
}

/// Whose key it was that someone showed.
type Met = (Signature, Share);

/// What comes of reading the rows for someone.
enum Reaction {
    Answer(Answer),
    /// More follows this.
    Follow(Json, Follower),
    Submit(Box<Submission>, Accepted),
    /// This machine's rows don't allow it, which may be because they are old.
    PlanAgain(Signature, Box<Wanted>),
    /// They may know how the machines are.
    Cluster,
    /// There was too much to read at once for whoever has this key.
    GoOn(Signature, Next),
}

type Next = Box<dyn FnOnce(&dyn Rows, &Visitor) -> visitor::Result<Reaction> + Send>;

/// What is said when a change is accepted.
struct Accepted {
    signature: Signature,
    id: RequestName,
    about: About,
    then: Then,
    how: How,
    /// What was wanted, if it was planned with rows that may be old. A refusal then says nothing yet.
    again: Option<Box<Wanted>>,
}

pub(super) struct Desk {
    post: Post,
    pieces: Arc<Room>,
    thread: Option<JoinHandle<()>>,
}

fn post() -> (Post, Receiver<News>) {
    let (news, inbox) = channel();
    (Post(news), inbox)
}

impl Post {
    fn send(&self, news: News) {
        // The desk may have stopped.
        let _ = self.0.send(news);
    }
}

/// The door of an earlier start may still have the address for a moment.
fn listen(address: SocketAddr) -> Result<TcpListener> {
    let end = Instant::now() + OLD_DOOR;
    loop {
        match TcpListener::bind(address) {
            Err(error) if error.kind() == ErrorKind::AddrInUse && Instant::now() < end => {
                thread::sleep(Duration::from_millis(10));
            }
            done => return done.map_err(|source| Error::Listen { address, source }),
        }
    }
}

impl Desk {
    pub(super) fn open(door: Door, handle: Handle) -> Result<Self> {
        let Door {
            program,
            address,
            identity,
        } = door;
        let setup = Setup {
            program,
            socket: listen(address)?,
            identity,
        };
        let (post, inbox) = post();
        let own = post.clone();
        let work = move || Keeper::new(own, handle, setup).run(&inbox);
        let thread = Builder::new().name("desk".into()).spawn(work)?;
        Ok(Self {
            post,
            pieces: Room::new(PIECES),
            thread: Some(thread),
        })
    }

    /// The reply to this request is there.
    pub(super) fn settled(&self, caller: Caller, id: RequestId) {
        self.post.send(News::Settled(caller, id));
    }

    /// A gateway got a part of an answer. This never waits, however much there is.
    pub(super) fn piece(&self, piece: colossal_gateway::Piece) {
        let bytes = piece.bytes.len() + size_of::<News>();
        if let Some(held) = self.pieces.take(bytes) {
            self.post.send(News::Piece(Piece { piece, _held: held }));
        }
    }

    /// Goes on with the panic of the thread, if it had one.
    pub(super) fn check(&mut self) {
        if let Some(thread) = self.thread.take_if(|thread| thread.is_finished())
            && let Err(panic) = thread.join()
        {
            panic::resume_unwind(panic);
        }
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.post.send(News::Stop);
        if let Some(thread) = self.thread.take() {
            // This may be the end after its panic.
            let _ = thread.join();
        }
    }
}
