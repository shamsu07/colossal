//! The way into the loop for other threads, such as those that talk to people.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::{fmt, io};

use colossal_core::{BoundaryId, Build, Digest, Name, Rows};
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
    Read(Reader),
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
        self.ask(Question::Read(Box::new(then)));
    }

    /// Finds out how the machines are, as far as this one knows.
    pub(super) fn cluster(&self, then: impl FnOnce(view::Cluster) + Send + 'static) {
        self.post.send(News::Cluster(Box::new(then)));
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

    fn ask(&self, question: Question) {
        self.post.send(News::Asked(question));
    }
}

/// Those who wait for an answer of the node.
#[derive(Default)]
pub(super) struct Askers {
    last: u64,
    waiting: BTreeMap<Asker, Waiting>,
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
            Question::Read(then) => {
                node.read(asker);
                Waiting::Reader(then)
            }
        };
        self.waiting.insert(asker, waiting);
    }

    /// Passes on an answer. The node answers everyone once.
    pub(super) fn answer(&mut self, node: &Node, asker: Asker, answer: Answer) {
        match self.waiting.remove(&asker) {
            Some(Waiting::Submitter(then)) => then(answer),
            Some(Waiting::Reader(then)) => {
                then((answer == Answer::Current).then(|| node.rows()));
            }
            None => {}
        }
    }
}
