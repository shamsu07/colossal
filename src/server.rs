//! One machine of a cluster: a [`Node`] with sockets, disks and a clock.
//!
//! One thread does everything that takes no time. It waits until something happens, tells the node,
//! and does what the node says. It never waits for anything else: other threads write to the disks,
//! and no connection gets more than its turn. What it knows of the kernel's rules is only how to
//! call the node.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fmt, io};

use colossal_core::Time;
use colossal_node::{Action, Config, Node, NodeId};
use colossal_store::Memory;
use rustix::event::{self, Timespec};
use rustix::io::Errno;

mod connection;
mod crew;
mod error;
mod handle;
mod inbox;
mod keys;
mod links;
#[cfg(test)]
mod testing;

pub use error::{Error, Result};
pub use handle::Handle;

use crew::{Crew, Duty};
use handle::Askers;
use inbox::{Inbox, News, Post};
use links::Links;

/// As the node wants it. A leader that is gone is replaced after one to two seconds.
const TICK: Duration = Duration::from_millis(100);
/// How many batches of the journal are written at once, so that what comes during one waits for a
/// part of it, and not for all of it and then for its own.
const BATCHES: usize = 3;
/// How far apart batches begin. A disk that takes less than this gets them one by one, since smaller
/// ones would only cost it more. A cloud's disk isn't asked for more than the 3,000 writes a second
/// that the usual ones allow.
const BETWEEN_BATCHES: Duration = Duration::from_micros(333);
/// While one writes a checkpoint, the other goes on with copies and the journal's next file.
const OTHER_CHORES: usize = 2;

/// What a server has to know at its start.
#[derive(Clone, Debug)]
pub struct Setup {
    /// For the log and the state. It has to be there.
    pub directory: PathBuf,
    pub id: NodeId,
    pub cluster: Cluster,
    pub memory: Memory,
    /// A checkpoint is taken when the log has grown by so many bytes.
    pub log: usize,
}

/// Where the machines of a cluster are. It can't change yet.
#[derive(Clone, Debug)]
pub enum Cluster {
    /// This machine is all there is.
    Alone,
    Together {
        /// Where each machine listens for the others, this one too.
        machines: BTreeMap<NodeId, SocketAddr>,
        /// A directory that holds
        ///
        /// - `key.pem`, this machine's private key, which nobody else may read,
        /// - `node-N.pem` for each machine N, this one too: its certificate, for the name
        ///   `node-N.colossal` and for both ends of a connection,
        /// - `ca.pem`, the certificate of whoever signed them.
        keys: PathBuf,
    },
}

pub struct Server {
    node: Node,
    /// None if this machine is alone.
    links: Option<Links>,
    journal: Crew,
    others: Crew,
    inbox: Inbox,
    post: Post,
    askers: Askers,
    next_tick: Instant,
    /// When the next batch may begin beside others.
    next_batch: Instant,
    /// Whether to look then, because a batch might have begun by now.
    is_batch_late: bool,
}

impl fmt::Debug for Server {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut server = formatter.debug_struct("Server");
        server.field("node", &self.node).finish_non_exhaustive()
    }
}

impl Server {
    /// Opens this machine's part of the cluster, or makes it if the directory is empty.
    pub fn open(setup: Setup) -> Result<Self> {
        let Setup {
            directory,
            id,
            cluster,
            memory,
            log,
        } = setup;
        let (members, links) = match cluster {
            Cluster::Alone => (BTreeSet::from([id]), None),
            Cluster::Together { machines, keys } => {
                let members = machines.keys().copied().collect();
                (members, Some(Links::open(id, machines, &keys)?))
            }
        };
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).map_err(io::Error::other)?;
        let config = Config {
            id,
            members,
            memory,
            log,
            history: None,
            seed,
        };
        let (inbox, post) = Inbox::new()?;
        let now = Instant::now();
        Ok(Self {
            node: Node::open(&directory, config)?,
            links,
            journal: Crew::new(Duty::Journal, BATCHES, &post)?,
            others: Crew::new(Duty::Other, OTHER_CHORES, &post)?,
            inbox,
            post,
            askers: Askers::default(),
            next_tick: now + TICK,
            next_batch: now,
            is_batch_late: false,
        })
    }

    pub fn handle(&self) -> Handle {
        Handle(self.post.clone())
    }

    /// Runs until something fails. The server then has to be opened again.
    pub fn run(mut self) -> Result<()> {
        loop {
            self.wait()?;
            self.node.set_time(now());
            self.hear();
            self.tick();
            self.act()?;
            self.begin_batch()?;
            if let Some(links) = &mut self.links {
                links.flush();
            }
        }
    }

    /// Waits until something happens or is due.
    fn wait(&mut self) -> Result<()> {
        let left = Timespec::try_from(self.time_left()).map_err(io::Error::other)?;
        let mut fds = vec![self.inbox.poll_fd()];
        fds.extend(self.links.iter().flat_map(Links::poll_fds));
        match event::poll(&mut fds, Some(&left)) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => return Err(io::Error::from(error).into()),
        }
        let ready = fds.iter().skip(1).map(|fd| !fd.revents().is_empty());
        let ready: Vec<bool> = ready.collect();
        if let Some(links) = &mut self.links {
            links.woken(ready);
        }
        Ok(())
    }

    /// How long the loop may wait if nothing happens.
    fn time_left(&self) -> Duration {
        let until = |at: Instant| at.saturating_duration_since(Instant::now());
        let batch = self.is_batch_late.then(|| until(self.next_batch));
        let wake = self.node.next_wake();
        let wake = wake.map(|Time(wake)| Duration::from_millis(wake.saturating_sub(now().0)));
        let others = [batch, wake].into_iter().flatten();
        others.fold(until(self.next_tick), Duration::min)
    }

    /// Tells the node what happened. What the disks have done comes first, since it may let go what
    /// others wait for.
    fn hear(&mut self) {
        for news in self.inbox.take() {
            match news {
                News::Done(hand, done) => {
                    self.node.did(done);
                    match hand.duty {
                        Duty::Journal => self.journal.is_back(hand),
                        Duty::Other => self.others.is_back(hand),
                    }
                }
                News::Asked(question) => self.askers.ask(&mut self.node, question),
            }
        }
        if let Some(links) = &mut self.links {
            for (from, message) in links.receive(Instant::now()) {
                self.node.receive(from, message);
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if now < self.next_tick {
            return;
        }
        self.node.tick();
        self.journal.check();
        self.others.check();
        self.next_tick += TICK;
        if self.next_tick <= now {
            // Those that were missed don't come all at once, which would look like a silent leader.
            self.next_tick = now + TICK;
        }
    }

    /// Does what the node wants done.
    fn act(&mut self) -> Result<()> {
        for action in self.node.take_actions()? {
            match action {
                Action::Tell(to, message) => {
                    if let Some(links) = &mut self.links {
                        links.tell(to, &message);
                    }
                }
                Action::Answer(asker, answer) => self.askers.answer(&self.node, asker, answer),
                Action::Do(chore) => self.others.give(chore),
                // There are no workers and gateways here, so agents wait.
                Action::Settled(..)
                | Action::Forget(_)
                | Action::Claim(_)
                | Action::Call(_)
                | Action::Stop(_) => {}
            }
        }
        Ok(())
    }

    /// Begins to write the next batch of the journal, if there is one and it is time for it.
    fn begin_batch(&mut self) -> Result<()> {
        let now = Instant::now();
        self.is_batch_late = false;
        if !self.journal.has_idle() {
            return Ok(());
        }
        if !self.journal.is_idle() && now < self.next_batch {
            self.is_batch_late = true;
        } else if let Some(batch) = self.node.take_batch()? {
            self.journal.give(batch);
            self.next_batch = now + BETWEEN_BATCHES;
        }
        Ok(())
    }
}

/// Milliseconds since 1970, by this machine's clock.
fn now() -> Time {
    let passed = SystemTime::now().duration_since(UNIX_EPOCH);
    let millis = passed.map_or(0, |passed| passed.as_millis());
    Time(u64::try_from(millis).unwrap_or(u64::MAX))
}
