//! The way into the loop for other threads, such as those that talk to people.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{fmt, io};

use colossal_core::{AgentRef, BoundaryId, Build, Digest, Name, Rows};
use colossal_door::view;
use colossal_gateway::Key;
use colossal_node::{Answer, Asker, Node, Submission};
use colossal_steps::Fault;

use super::inbox::{News, Post};
use super::seal::Seal;
use super::workers::Preparer;

/// Asks a server something from any thread. What is to be done with the answer runs in the server's
/// loop, so it has to be quick. It is dropped without a call if the server ends first.
#[derive(Clone)]
pub struct Handle {
    pub(super) post: Post,
    pub(super) seal: Arc<Seal>,
}

impl fmt::Debug for Handle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Handle")
    }
}

type Submitter = Box<dyn FnOnce(Answer) + Send>;
type Reader = Box<dyn FnOnce(Option<&dyn Rows>) + Send>;
pub(super) type Counter = Box<dyn FnOnce(view::Cluster) + Send>;

pub(super) enum Question {
    Submit(Box<Submission>, Submitter),
    Read(Age, Reader),
}

/// Which rows someone reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Age {
    /// They hold everything that was accepted before now, which only the leader and a majority can say.
    Current,
    /// Those that this machine has. They may lack what someone has just heard of, so whatever comes of
    /// them has to be checked again.
    Here,
}

/// A program that isn't in the state yet.
pub(super) struct NewProgram {
    pub(super) owner: BoundaryId,
    pub(super) text: String,
    pub(super) then: Preparer,
}

impl Handle {
    /// Asks for this to be accepted. See [`Answer`] for what may come of it.
    pub fn submit(&self, submission: Submission, then: impl FnOnce(Answer) + Send + 'static) {
        self.ask(Question::Submit(Box::new(submission), Box::new(then)));
    }

    /// Reads rows that hold everything accepted before now, on any machine. It gets none if nobody
    /// can say now whether they do. Ask again then.
    pub fn read(&self, then: impl FnOnce(Option<&dyn Rows>) + Send + 'static) {
        self.read_of(Age::Current, then);
    }

    pub(super) fn read_of(&self, age: Age, then: impl FnOnce(Option<&dyn Rows>) + Send + 'static) {
        self.ask(Question::Read(age, Box::new(then)));
    }

    /// Finds out how the machines are, as far as this one knows.
    pub(super) fn cluster(&self, then: impl FnOnce(view::Cluster) + Send + 'static) {
        self.post.send(News::Cluster(Box::new(then)));
    }

    /// Lets other machines know that people here follow these agents.
    pub(super) fn follow(&self, agents: Vec<AgentRef>) {
        self.post.send(News::Follow(agents));
    }

    /// Finds out whether a program for this boundary loads, and what this machine's engine makes of
    /// it, which [`Command::PutProgram`](colossal_core::Command::PutProgram) has to say.
    pub fn prepare(
        &self,
        owner: BoundaryId,
        text: String,
        then: impl FnOnce(Result<Build, Fault>) + Send + 'static,
    ) {
        let then = Box::new(then);
        self.post
            .send(News::Program(NewProgram { owner, text, then }));
    }

    /// Seals a key for the tools of this boundary, as
    /// [`BoundaryChange::PutToolKey`](colossal_core::BoundaryChange::PutToolKey) has to say it. No
    /// submission may ever hold the key itself.
    pub fn seal(&self, boundary: BoundaryId, name: &Name, key: Key) -> io::Result<Vec<u8>> {
        self.seal.close(boundary, name, key)
    }

    /// The digest of a request that holds a key, for the log. It says whether two requests are the
    /// same, and nobody without the cluster's key can try out what they hold.
    pub fn digest(&self, request: &[u8]) -> Digest {
        self.seal.digest(request)
    }

    /// Has this machine leave: another one leads, nothing new begins here, and
    /// [`Server::run`](super::Server::run) returns once the calls that it has are over, or after
    /// twenty seconds.
    pub fn leave(&self) {
        self.post.send(News::Leave);
    }

    fn ask(&self, question: Question) {
        self.post.send(News::Asked(question));
    }
}

/// How long the loop goes on with reads before it does something else.
const READS: Duration = Duration::from_millis(2);

/// Those who wait for an answer of the node.
#[derive(Default)]
pub(super) struct Askers {
    last: u64,
    waiting: BTreeMap<Asker, Waiting>,
    /// Those for whom the rows are current.
    readers: VecDeque<Reader>,
}

enum Waiting {
    Submitter(Submitter),
    Reader(Reader),
}

impl Askers {
    pub(super) fn ask(&mut self, node: &mut Node, question: Question) {
        self.last += 1;
        let asker = Asker(self.last);
        let waiting = match question {
            Question::Submit(submission, then) => {
                node.submit(asker, *submission);
                Waiting::Submitter(then)
            }
            Question::Read(Age::Current, then) => {
                node.read(asker);
                Waiting::Reader(then)
            }
            Question::Read(Age::Here, then) => return self.readers.push_back(then),
        };
        self.waiting.insert(asker, waiting);
    }

    /// Passes on an answer. The node answers everyone once.
    pub(super) fn answer(&mut self, asker: Asker, answer: Answer) {
        match self.waiting.remove(&asker) {
            Some(Waiting::Submitter(then)) => then(answer),
            Some(Waiting::Reader(then)) if answer == Answer::Current => {
                self.readers.push_back(then);
            }
            Some(Waiting::Reader(then)) => then(None),
            None => {}
        }
    }

    /// Lets a few read, and at least one if there is any. The others have to wait for the next time.
    pub(super) fn read(&mut self, rows: &dyn Rows) {
        let end = Instant::now() + READS;
        while let Some(then) = self.readers.pop_front() {
            then(Some(rows));
            if Instant::now() >= end {
                return;
            }
        }
    }

    pub(super) fn has_readers(&self) -> bool {
        !self.readers.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::{fs, thread};

    use super::super::inbox::Inbox;
    use super::*;

    #[test]
    fn reads_that_take_long_leave_the_loop_time_for_the_rest() {
        let mut askers = Askers::default();
        let (sender, read) = channel();
        for number in 0..10 {
            let sender = sender.clone();
            askers.readers.push_back(Box::new(move |_| {
                thread::sleep(READS / 2);
                sender.send(number).unwrap();
            }));
        }
        let rows = BTreeMap::new();
        askers.read(&rows);
        assert!((1..=2).contains(&read.try_iter().count()));
        assert!(askers.has_readers());
        while askers.has_readers() {
            askers.read(&rows);
        }
        assert_eq!(read.try_iter().last(), Some(9));
    }

    #[test]
    fn a_digest_can_be_made_only_with_the_key_of_the_cluster() {
        let digest = |key: [u8; 32]| {
            let file = tempfile::NamedTempFile::new().unwrap();
            fs::write(file.path(), key).unwrap();
            let handle = Handle {
                post: Inbox::new().unwrap().1,
                seal: Arc::new(Seal::read(file.path()).unwrap()),
            };
            handle.digest(b"a request")
        };
        assert_eq!(digest([1; 32]), digest([1; 32]));
        assert_ne!(digest([1; 32]), digest([2; 32]));
    }
}
