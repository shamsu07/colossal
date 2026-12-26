//! The node's half of the door: finds out who asks and whether they may, looks things up, hands
//! changes to the kernel, and keeps those who wait.
//!
//! It is a thread of its own, which asks the kernel through a [`Handle`] and never makes it wait. What
//! runs in the kernel's loop reads a bounded part of the rows.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use colossal_core::{Attempt, BoundaryId, CallName, Caller, Digest, Name, RequestId, Time};
use colossal_door::{About, Answer, Heard, How, Json, RequestName, Signature, ToolSecret, view};
use colossal_node::Submission;

use crate::world::Handle;

mod agents;
mod changes;
mod doorway;
mod dry;
mod followers;
mod keeper;
mod looks;
mod pages;
mod places;
mod questions;
mod stuck;
mod visitor;
mod why;

use changes::Then;
pub(crate) use doorway::Setup;
use followers::{AskId, Audience, Follower, Piece};
use keeper::Keeper;
use looks::Look;

/// Pieces that the desk hasn't looked at. Beyond that they are lost, and those who listen hear it.
const PIECES: usize = 10_000;

/// Makes the start of a machine of a program's text, or says what is wrong with it.
pub(crate) type Compile = Arc<dyn Fn(&[u8]) -> std::result::Result<Digest, String> + Send + Sync>;

/// What a desk needs of its node besides the rows.
#[derive(Clone)]
pub(crate) struct Machines {
    pub(crate) cluster: Arc<dyn Fn() -> view::Cluster + Send + Sync>,
    pub(crate) metrics: Arc<dyn Fn() -> view::Metrics + Send + Sync>,
    pub(crate) compile: Compile,
}

/// Tells the desk something, from any thread.
#[derive(Clone)]
pub(crate) struct Post {
    news: Sender<News>,
    pieces: Arc<AtomicUsize>,
}

pub(crate) struct Inbox(Receiver<News>);

enum News {
    Door(u64, Heard),
    Came(AskId, Reaction),
    Submitted(AskId, Accepted, colossal_node::Answer),
    Settled(Caller, RequestId),
    Piece(Piece),
    Audience(CallName, Audience),
    Looked(Vec<(AskId, Look)>),
    Process(Sender<Option<u32>>),
    Stop,
}

/// What comes of reading the rows for someone.
enum Reaction {
    Answer(Answer),
    /// More follows this.
    Follow(Json, Follower),
    Submit(Box<Submission>, Accepted),
    ToolKey(RequestName, BoundaryId, Name, Option<ToolSecret>),
}

/// What is said when a change is accepted.
struct Accepted {
    signature: Signature,
    id: RequestName,
    about: About,
    then: Then,
    how: How,
}

pub(crate) struct Desk {
    post: Post,
    thread: Option<JoinHandle<()>>,
}

pub(crate) fn post() -> (Post, Inbox) {
    let (news, inbox) = channel();
    let pieces = Arc::default();
    (Post { news, pieces }, Inbox(inbox))
}

impl Post {
    fn send(&self, news: News) {
        // The desk may have stopped.
        let _ = self.news.send(news);
    }

    /// The reply to this request is there.
    pub(crate) fn settled(&self, caller: Caller, id: RequestId) {
        self.send(News::Settled(caller, id));
    }

    /// Never waits, however much there is.
    pub(crate) fn piece(&self, attempt: Attempt, at: u64, bytes: Vec<u8>) {
        if self.pieces.fetch_add(1, Ordering::Relaxed) < PIECES {
            self.send(News::Piece(Piece { attempt, at, bytes }));
        } else {
            self.pieces.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Desk {
    pub(crate) fn start(
        (post, Inbox(inbox)): (Post, Inbox),
        handle: Handle,
        machines: Machines,
        setup: Setup,
    ) -> Self {
        let mut keeper = Keeper::new(post.clone(), handle, machines, setup);
        let thread = thread::spawn(move || keeper.run(&inbox));
        Self {
            post,
            thread: Some(thread),
        }
    }

    /// The number of the door's process, if one runs.
    pub(crate) fn process(&self) -> Option<u32> {
        let (answer, process) = channel();
        self.post.send(News::Process(answer));
        process.recv().ok().flatten()
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.post.send(News::Stop);
        if let Some(thread) = self.thread.take() {
            // If it panicked, the test fails for what it didn't hear.
            let _ = thread.join();
        }
    }
}

pub(crate) fn clock() -> Time {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.expect("it is past 1970").as_millis();
    Time(u64::try_from(now).expect("it is long until then"))
}
