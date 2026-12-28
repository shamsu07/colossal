//! The door that runs now. When it ends, another one takes its place.

use std::collections::HashMap;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::{Duration, Instant};

use colossal_door::{Answer, Identity, Live, Process};

use super::followers::AskId;
use super::shares::Shares;
use super::{Met, News, Post};

/// What a door may say before the desk has heard the first of it. Then the door has to wait.
const UNHEARD: usize = 8;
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
    door: Option<Running>,
    /// What it asked.
    open: HashMap<u64, Stage>,
    pub(crate) shares: Shares,
    /// Those of all asks without an answer.
    bytes: usize,
    started: Instant,
    pause: Duration,
    /// Why no door starts, as far as it was reported.
    trouble: Option<String>,
}

struct Running {
    process: Process,
    /// Has something for each word that the door said and nobody has heard.
    unheard: Receiver<()>,
    is_ready: bool,
}

/// How far an ask has come, until its last answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// It has no answer yet, and takes up so many bytes.
    Asked(usize),
    /// The same, but nobody waits any more. What was begun for it goes on all the same.
    Left(usize),
    /// It has an answer, after which more comes.
    Follows,
}

impl Stage {
    fn bytes(self) -> usize {
        match self {
            Self::Asked(bytes) | Self::Left(bytes) => bytes,
            Self::Follows => 0,
        }
    }
}

impl Doorway {
    pub(crate) fn new(setup: Setup, post: Post) -> Self {
        let mut doorway = Self {
            setup,
            post,
            number: 0,
            door: None,
            open: HashMap::new(),
            shares: Shares::default(),
            bytes: 0,
            started: Instant::now(),
            pause: PAUSES.0,
            trouble: None,
        };
        doorway.start();
        doorway
    }

    fn start(&mut self) {
        self.number += 1;
        self.started = Instant::now();
        let (post, number) = (self.post.clone(), self.number);
        let (said, unheard) = sync_channel(UNHEARD);
        let hear = move |heard| {
            // It fails if this door was ended, and then nobody wants to hear it.
            if said.send(()).is_ok() {
                post.send(News::Door(number, heard));
            }
        };
        let Setup {
            program,
            socket,
            identity,
        } = &self.setup;
        let process = Process::start(program, socket, identity.clone(), hear);
        let trouble = process.as_ref().err().map(ToString::to_string);
        if let Some(trouble) = &trouble
            && self.trouble.as_ref() != Some(trouble)
        {
            eprintln!("no door starts: {trouble}");
        }
        self.trouble = trouble;
        match process {
            Ok(process) => {
                self.door = Some(Running {
                    process,
                    unheard,
                    is_ready: false,
                });
            }
            Err(_) => self.end(),
        }
    }

    /// Ends the door that runs, and everyone's connections with it.
    pub(crate) fn end(&mut self) {
        self.door = None;
        self.open.clear();
        self.shares.clear();
        self.bytes = 0;
        self.pause = if self.started.elapsed() > LONG {
            PAUSES.0
        } else {
            (self.pause * 2).min(PAUSES.1)
        };
    }

    /// When to call [`Self::tend`] next.
    pub(crate) fn due(&self) -> Option<Instant> {
        match &self.door {
            None => Some(self.started + self.pause),
            Some(door) => (!door.is_ready).then(|| self.started + START),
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

    fn is_current(&self, number: u64) -> bool {
        self.door.is_some() && self.number == number
    }

    /// Whether this is word from the door that runs, which may say another one then. The last words of
    /// one that was ended may come later.
    pub(crate) fn hears(&self, number: u64) -> bool {
        let door = self.door.as_ref().filter(|_| self.number == number);
        door.is_some_and(|door| door.unheard.try_recv().is_ok())
    }

    pub(crate) fn is_ready(&mut self) {
        if let Some(door) = &mut self.door {
            door.is_ready = true;
        }
    }

    /// False if no door of ours would ask so much.
    pub(crate) fn asked(&mut self, number: u64, bytes: usize) -> bool {
        self.open.insert(number, Stage::Asked(bytes));
        self.bytes += bytes;
        self.open.len() <= Process::ASKS && self.bytes <= Process::BYTES
    }

    /// Someone has looked up whose key it was. False if those have too many asks under way.
    pub(crate) fn met(&mut self, id: AskId, (signature, share): Met) -> bool {
        !self.is_current(id.door) || self.shares.met(id.number, signature, share)
    }

    /// Nobody waits for this any more.
    pub(crate) fn left(&mut self, number: u64) {
        match self.open.get(&number) {
            Some(Stage::Asked(bytes)) => {
                self.open.insert(number, Stage::Left(*bytes));
            }
            Some(Stage::Follows) => {
                self.open.remove(&number);
                self.shares.end(number);
            }
            Some(Stage::Left(_)) | None => {}
        }
    }

    fn close(&mut self, id: AskId) -> Option<Stage> {
        if !self.is_current(id.door) {
            return None;
        }
        let stage = self.open.remove(&id.number)?;
        self.shares.end(id.number);
        self.bytes -= stage.bytes();
        Some(stage)
    }

    /// The last answer, which the door wants to have even if nobody waits for it. False if the door
    /// is gone.
    pub(crate) fn answer(&mut self, id: AskId, answer: Answer) -> bool {
        self.close(id).is_none() || self.send(|door| door.answer(id.number, answer))
    }

    /// An answer after which more comes, if anyone still [follows](Self::follows).
    pub(crate) fn open(&mut self, id: AskId, answer: Answer) -> bool {
        let stage = self.open.get_mut(&id.number);
        match stage.filter(|_| self.door.is_some() && self.number == id.door) {
            None => return true,
            Some(Stage::Left(_)) => {
                self.close(id);
            }
            Some(stage) => {
                self.bytes -= stage.bytes();
                *stage = Stage::Follows;
            }
        }
        self.send(|door| door.answer(id.number, answer))
    }

    pub(crate) fn follows(&self, id: AskId) -> bool {
        self.is_current(id.door) && self.open.get(&id.number) == Some(&Stage::Follows)
    }

    pub(crate) fn tell(&mut self, id: AskId, live: Live) -> bool {
        !self.follows(id) || self.send(|door| door.tell(id.number, live))
    }

    fn send(&mut self, send: impl FnOnce(&mut Process) -> std::io::Result<()>) -> bool {
        let door = self.door.as_mut();
        door.is_some_and(|door| send(&mut door.process).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt as _;

    use colossal_core::{Caller, Digest, Prefix};
    use colossal_door::Signature;
    use tempfile::TempDir;

    use super::*;

    /// The way in, where doors run this program, and what the desk would hear.
    fn doorway(program: impl Into<PathBuf>) -> (Doorway, Receiver<News>) {
        let (post, inbox) = super::super::post();
        let setup = Setup {
            program: program.into(),
            socket: TcpListener::bind("127.0.0.1:0").unwrap(),
            identity: None,
        };
        (Doorway::new(setup, post), inbox)
    }

    /// A door that does this. Its connection to the node is at 0.
    fn door(folder: &TempDir, script: &str) -> PathBuf {
        let program = folder.path().join("door");
        fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&program, Permissions::from_mode(0o700)).unwrap();
        program
    }

    const LISTENS: &str = "exec cat <&0 >/dev/null";

    #[test]
    fn doors_that_do_not_last_start_ever_more_slowly() {
        let (mut doorway, _inbox) = doorway("/no/such/program");
        let mut pauses = Vec::new();
        for _ in 0..8 {
            let due = doorway.due().unwrap();
            pauses.push((due - doorway.started).as_millis());
            doorway.tend(due);
        }
        assert_eq!(pauses, [100, 200, 400, 800, 1_600, 3_200, 5_000, 5_000]);
    }

    #[test]
    fn a_door_that_was_ended_has_no_say() {
        let folder = tempfile::tempdir().unwrap();
        let (mut doorway, _inbox) = doorway(door(&folder, LISTENS));
        assert!(doorway.is_current(1));
        doorway.end();
        assert!(!doorway.is_current(1));
        let due = doorway.due().unwrap();
        doorway.tend(due);
        assert!(doorway.is_current(2) && !doorway.is_current(1));
    }

    #[test]
    fn a_door_that_asks_more_than_ours_would_is_found_out() {
        let (mut doorway, _inbox) = doorway("/no/such/program");
        let most = u64::try_from(Process::ASKS).unwrap();
        assert!((1..=most).all(|number| doorway.asked(number, 1)));
        assert!(!doorway.asked(most + 1, 1));
    }

    #[test]
    fn a_door_that_says_more_than_ours_would_is_found_out() {
        const LONG: usize = 16 << 20;
        let folder = tempfile::tempdir().unwrap();
        let (mut doorway, _inbox) = doorway(door(&folder, LISTENS));
        let id = |number| AskId { door: 1, number };
        let full = || Answer::Text(String::new());
        assert!((1..=16).all(|number| doorway.asked(number, LONG)));
        // One that waits for more has been read.
        assert!(doorway.open(id(1), full()) && doorway.follows(id(1)));
        assert!(doorway.asked(17, LONG));
        // One that nobody waits for is still there.
        doorway.left(2);
        assert!(!doorway.asked(18, 1));
        assert!(doorway.answer(id(18), full()));
        assert!(doorway.open(id(2), full()) && !doorway.follows(id(2)));
        assert!(doorway.asked(19, LONG));
        for number in 1..=19 {
            assert!(doorway.answer(id(number), full()));
        }
        assert_eq!((doorway.bytes, doorway.open.len()), (0, 0));
    }

    #[test]
    fn an_ask_takes_its_share_until_nothing_more_comes_of_it() {
        let folder = tempfile::tempdir().unwrap();
        let (mut doorway, _inbox) = doorway(door(&folder, LISTENS));
        let id = |number| AskId { door: 1, number };
        let key = Signature {
            caller: Caller::FIRST,
            hash: Digest([1; 32]),
        };
        let full = || Answer::Text(String::new());
        for number in 1..=4 {
            assert!(doorway.asked(number, 1) && doorway.shares.begin(number, key));
            assert!(doorway.met(id(number), (key, Some(Prefix::NONE))));
            assert_eq!(doorway.shares.under_way(), 1);
            match number {
                1 => assert!(doorway.answer(id(1), full())),
                2 => {
                    assert!(doorway.open(id(2), full()) && doorway.shares.under_way() == 1);
                    doorway.left(2);
                }
                3 => {
                    doorway.left(3);
                    assert!(doorway.shares.under_way() == 1 && doorway.open(id(3), full()));
                }
                _ => doorway.end(),
            }
            assert_eq!(doorway.shares.under_way(), 0);
        }
        // Late word of the door before says nothing of this one.
        let due = doorway.due().unwrap();
        doorway.tend(due);
        assert!(doorway.asked(4, 1) && doorway.shares.begin(4, key));
        assert!(doorway.met(id(4), (key, None)));
        assert_eq!(doorway.shares.of(key), Some(Prefix::NONE));
    }

    /// The desk is as slow as can be here: it hears nothing.
    #[test]
    fn a_door_that_talks_on_has_to_wait_until_it_is_heard() {
        let folder = tempfile::tempdir().unwrap();
        // It says that it is ready, and leaves the ask 0 for ever.
        let ready = r"printf '\1\0\0\0\0' >&0";
        let leave = r"while :; do printf '\2\0\0\0\2\0'; done >&0";
        let door = door(&folder, &format!("{ready}\n{leave}"));
        let (doorway, inbox) = doorway(door);
        let next = |wait| inbox.recv_timeout(wait).ok();
        for _ in 0..UNHEARD {
            assert!(next(Duration::from_secs(20)).is_some());
        }
        assert!(next(Duration::from_millis(500)).is_none());
        assert!(!doorway.hears(2) && doorway.hears(1));
        assert!(next(Duration::from_secs(20)).is_some());
        assert!(next(Duration::from_millis(500)).is_none());
    }
}
