//! A door, and a node that answers at once.

use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use colossal_core::{Caller, Digest};
use colossal_door::view::{Done, Request, RequestState};
use colossal_door::{
    Answer, Ask, Code, Heard, How, Identity, Json, Key, Problem, Process, Question, What,
};
use serde_json::json;

use crate::client::Client;

const SECRET: &str = "5555555555555555555555555555555555555555555555555555555555555555";

pub(crate) struct Bench {
    door: Arc<Mutex<Option<Process>>>,
    pub(crate) address: SocketAddr,
    /// The only good one.
    pub(crate) key: String,
    /// Those who wait for a reply, which never comes.
    pub(crate) waiting: Arc<AtomicUsize>,
}

/// Everyone is there but those whose names begin with "no". A change is made in the record 7.
fn node(ask: Ask) -> Answer {
    if ask.signature.hash != Digest::of(SECRET.as_bytes()) {
        return Problem::denied(Code::NoKey).into();
    }
    let name = match ask.what {
        What::Question(Question::Agent(name) | Question::Program(name)) => name.0,
        What::Question(_) => String::new(),
        What::Change { id, how, .. } => {
            return Answer::Open(match how {
                How::Make | How::Try => Json::of(&Done {
                    id: id.to_string(),
                    record: 7,
                }),
                How::Follow(_) => Json::of(&Request::new(id, RequestState::Waiting)),
            });
        }
    };
    if name.starts_with("no") {
        return Problem::new(Code::NoAgent, format!("no such agent: {name}")).into();
    }
    Answer::Found(Json::of(&json!({ "name": name })))
}

impl Bench {
    pub(crate) fn new(identity: Option<Identity>) -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        let door = Arc::new(Mutex::new(None::<Process>));
        let waiting = Arc::new(AtomicUsize::new(0));
        let (doors, count) = (door.clone(), waiting.clone());
        let hear = move |heard| {
            let Heard::Ask { number, ask, .. } = heard else {
                return;
            };
            if let What::Change { how, .. } = &ask.what
                && how.follow().is_some()
            {
                count.fetch_add(1, Ordering::Relaxed);
            }
            let mut door = doors.lock().unwrap();
            let door = door.as_mut().expect("it asks after it has begun");
            door.answer(number, node(*ask)).unwrap();
        };
        let program = Path::new(env!("CARGO_BIN_EXE_door"));
        let mut begun = door.lock().unwrap();
        *begun = Some(Process::start(program, &socket, identity, hear).unwrap());
        drop(begun);
        Self {
            door,
            address,
            key: format!("{}{SECRET}", Key::start(Caller::FIRST)),
            waiting,
        }
    }

    pub(crate) fn client(&self) -> Client {
        Client::new(self.address, &self.key)
    }

    pub(crate) fn process(&self) -> u32 {
        self.door.lock().unwrap().as_ref().unwrap().id()
    }

    /// The memory of the door's process that is in use, in KB.
    pub(crate) fn memory(&self) -> u64 {
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &self.process().to_string()])
            .output();
        let text = String::from_utf8(output.unwrap().stdout).unwrap();
        text.trim().parse().unwrap()
    }
}

impl Drop for Bench {
    /// What hears the door has it too, for as long as it runs.
    fn drop(&mut self) {
        self.door.lock().unwrap().take();
    }
}
