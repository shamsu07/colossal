//! Threads that run chores, so that the loop never waits for a disk.

use std::collections::VecDeque;
use std::sync::mpsc::{Sender, channel};
use std::thread::{Builder, JoinHandle};
use std::{io, panic};

use super::inbox::{News, Post};
use super::room::{Disk, Measure};

/// Who did a chore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Hand {
    pub(super) duty: Duty,
    number: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Duty {
    /// Batches for the journal.
    Journal,
    /// The node's other work, which may take many seconds.
    Other,
    /// What programs begin with. Customers can ask for much of it.
    Starts,
}

/// Work that waits for a disk.
pub(super) enum Chore {
    Node(colossal_node::Chore),
    Steps(colossal_steps::Chore),
    Measure(Measure),
}

/// What came of a [`Chore`].
pub(super) enum Done {
    Node(colossal_node::Done),
    Steps(colossal_steps::Did),
    Measured(io::Result<Disk>),
}

impl Chore {
    fn run(self) -> Done {
        match self {
            Self::Node(chore) => Done::Node(chore.run()),
            Self::Steps(chore) => Done::Steps(chore.run()),
            Self::Measure(measure) => Done::Measured(measure.run()),
        }
    }
}

pub(super) struct Crew {
    threads: Vec<Thread>,
    /// Those with nothing to do.
    idle: Vec<Hand>,
    /// For whoever is idle first.
    waiting: VecDeque<Chore>,
}

struct Thread {
    chores: Sender<Chore>,
    handle: JoinHandle<()>,
}

impl Crew {
    pub(super) fn new(duty: Duty, count: usize, post: &Post) -> io::Result<Self> {
        let hands = (0..count).map(|number| Hand { duty, number });
        let threads = hands
            .clone()
            .map(|hand| Thread::spawn(hand, post.clone()))
            .collect::<io::Result<_>>()?;
        Ok(Self {
            threads,
            idle: hands.collect(),
            waiting: VecDeque::new(),
        })
    }

    pub(super) fn has_idle(&self) -> bool {
        !self.idle.is_empty()
    }

    pub(super) fn is_idle(&self) -> bool {
        self.idle.len() == self.threads.len()
    }

    /// Has a chore done, at once if anyone is idle.
    pub(super) fn give(&mut self, chore: Chore) {
        self.waiting.push_back(chore);
        self.go_on();
    }

    /// This hand is done with its chore.
    pub(super) fn is_back(&mut self, hand: Hand) {
        self.idle.push(hand);
        self.go_on();
    }

    fn go_on(&mut self) {
        while !self.waiting.is_empty()
            && let Some(hand) = self.idle.pop()
            && let Some(chore) = self.waiting.pop_front()
        {
            // It fails only after a panic, which `check` finds.
            let _ = self.threads[hand.number].chores.send(chore);
        }
    }

    /// Goes on with the panic of a thread that had one. Whatever it was doing never gets done.
    pub(super) fn check(&mut self) {
        let has_ended = |thread: &mut Thread| thread.handle.is_finished();
        for thread in self.threads.extract_if(.., has_ended) {
            if let Err(panic) = thread.handle.join() {
                panic::resume_unwind(panic);
            }
        }
    }
}

impl Drop for Crew {
    /// Waits for what is under way, since whoever opens the node again must be the only one that
    /// writes.
    fn drop(&mut self) {
        for Thread { chores, handle } in self.threads.drain(..) {
            drop(chores);
            // A panic has been reported by now, and this may be the end after another one.
            let _ = handle.join();
        }
    }
}

impl Thread {
    fn spawn(hand: Hand, post: Post) -> io::Result<Self> {
        let (chores, queue) = channel::<Chore>();
        let work = move || {
            for chore in queue {
                post.send(News::Done(hand, chore.run()));
            }
        };
        let handle = Builder::new().name("chores".into()).spawn(work)?;
        Ok(Self { chores, handle })
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::super::inbox::Inbox;
    use super::*;

    #[test]
    #[should_panic(expected = "a chore that fails")]
    fn a_panic_in_a_thread_goes_on_in_the_loop() {
        let (_inbox, post) = Inbox::new().unwrap();
        let mut crew = Crew::new(Duty::Other, 2, &post).unwrap();
        crew.check();
        crew.threads[1].handle = thread::spawn(|| panic!("a chore that fails"));
        while !crew.threads[1].handle.is_finished() {
            thread::yield_now();
        }
        crew.check();
    }
}
