//! The door that runs now. When it ends, another one takes its place.

use std::collections::HashSet;
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use colossal_door::{Answer, Identity, Live, Process};

use super::followers::AskId;
use super::{News, Post};

/// A door of ours never has more asks open.
const ASKS: usize = 20_000;
/// Until a new door lets people in.
const START: Duration = Duration::from_secs(10);
/// After a door that ended soon, the next one waits for twice as long, up to the second of these.
const PAUSES: (Duration, Duration) = (Duration::from_millis(50), Duration::from_secs(5));
/// A door that ran for so long didn't end soon.
const LONG: Duration = Duration::from_secs(10);

/// What each door gets.
pub(crate) struct Setup {
    pub(crate) program: PathBuf,
    pub(crate) socket: TcpListener,
    pub(crate) identity: Option<Identity>,
}

pub(crate) struct Doorway {
    setup: Setup,
    post: Post,
    /// Of the last one started.
    number: u64,
    door: Option<Process>,
    /// Those that it asked and that have no last answer.
    open: HashSet<u64>,
    is_ready: bool,
    started: Instant,
    pause: Duration,
}

impl Doorway {
    pub(crate) fn new(setup: Setup, post: Post) -> Self {
        let mut doorway = Self {
            setup,
            post,
            number: 0,
            door: None,
            open: HashSet::new(),
            is_ready: false,
            started: Instant::now(),
            pause: PAUSES.0,
        };
        doorway.start();
        doorway
    }

    fn start(&mut self) {
        self.number += 1;
        self.started = Instant::now();
        let (post, number) = (self.post.clone(), self.number);
        let hear = move |heard| post.send(News::Door(number, heard));
        let Setup {
            program,
            socket,
            identity,
        } = &self.setup;
        self.door = Process::start(program, socket, identity.clone(), hear).ok();
    }

    /// Ends the door that runs, and everyone's connections with it.
    pub(crate) fn end(&mut self) {
        self.door = None;
        self.open.clear();
        self.is_ready = false;
        self.pause = if self.started.elapsed() > LONG {
            PAUSES.0
        } else {
            (self.pause * 2).min(PAUSES.1)
        };
    }

    /// When to call [`Self::tend`] next.
    pub(crate) fn due(&self) -> Option<Instant> {
        match (&self.door, self.is_ready) {
            (None, _) => Some(self.started + self.pause),
            (Some(_), false) => Some(self.started + START),
            (Some(_), true) => None,
        }
    }

    /// Starts the next door if it is time. True if one had to be ended.
    pub(crate) fn tend(&mut self, now: Instant) -> bool {
        if self.due().is_none_or(|due| now < due) {
            return false;
        }
        if self.door.is_some() {
            self.end();
            return true;
        }
        self.start();
        false
    }

    pub(crate) fn is_current(&self, number: u64) -> bool {
        self.door.is_some() && self.number == number
    }

    pub(crate) fn is_ready(&mut self) {
        self.is_ready = true;
    }

    /// False if no door of ours would ask so much.
    pub(crate) fn asked(&mut self, number: u64) -> bool {
        self.open.insert(number);
        self.open.len() <= ASKS
    }

    pub(crate) fn left(&mut self, number: u64) {
        self.open.remove(&number);
    }

    /// The last answer. False if the door is gone.
    pub(crate) fn answer(&mut self, id: AskId, answer: Answer) -> bool {
        let is_open = self.is_current(id.door) && self.open.remove(&id.number);
        !is_open || self.send(|door| door.answer(id.number, answer))
    }

    /// An answer after which more comes.
    pub(crate) fn open(&mut self, id: AskId, answer: Answer) -> bool {
        let is_open = self.is_current(id.door) && self.open.contains(&id.number);
        !is_open || self.send(|door| door.answer(id.number, answer))
    }

    pub(crate) fn tell(&mut self, id: AskId, live: Live) -> bool {
        let is_open = self.is_current(id.door) && self.open.contains(&id.number);
        !is_open || self.send(|door| door.tell(id.number, live))
    }

    fn send(&mut self, send: impl FnOnce(&mut Process) -> std::io::Result<()>) -> bool {
        self.door.as_mut().is_some_and(|door| send(door).is_ok())
    }

    /// The process that runs now.
    pub(crate) fn id(&self) -> Option<u32> {
        self.door.as_ref().map(Process::id)
    }
}
