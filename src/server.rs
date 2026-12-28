//! One machine of a cluster: a [`Node`] with sockets, disks and a clock.
//!
//! One thread does everything that takes no time. It waits until something happens, tells the node,
//! and does what the node says. It never waits for anything else: other threads write to the disks,
//! and no connection gets more than its turn. What it knows of the kernel's rules is only how to
//! call the node.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, TryLockError};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fmt, io, thread};

use colossal_core::Time;
use colossal_node::{Action, Config, Node, NodeId};
use colossal_store::Memory;
use rustix::event::{self, Timespec};
use rustix::io::Errno;

mod calls;
mod cluster;
mod connection;
mod crew;
mod desk;
mod engine;
mod error;
mod handle;
mod health;
mod inbox;
mod keys;
mod links;
mod live;
mod replay;
mod room;
mod seal;
#[cfg(test)]
mod testing;
mod watch;
mod workers;

pub use calls::Gateways;
pub use colossal_door::Identity;
pub use desk::Door;
pub use engine::{Engine, Probe};
pub use error::{Error, Result};
pub use handle::Handle;
pub use replay::{Difference, Replay, Unchecked, What, Wish, replay};
pub use room::Space;
pub use watch::{Call, End, Moment, Scope, Seen, Step, Watch};
pub use workers::Workers;

use calls::{Calls, wait_for_the_last_ones};
use connection::Word;
use crew::{Chore, Crew, Done, Duty};
use desk::Desk;
use handle::Askers;
use health::Health;
use inbox::{Inbox, News, Post};
use links::Links;
use live::{Elsewhere, Live};
use room::Room;
use seal::Seal;
use watch::Watcher;
use workers::Shift;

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
/// Each reads or writes up to 256 MiB, so more of them would only wait for each other.
const START_CHORES: usize = 2;
const LAST_CHILD: Duration = Duration::from_secs(1);

/// What a server has to know at its start.
#[derive(Clone, Debug)]
pub struct Setup {
    /// For the log and the state. It has to be there.
    pub directory: PathBuf,
    pub id: NodeId,
    pub cluster: Cluster,
    /// The cluster's key: 32 random bytes that are the same on every machine. It opens the keys of
    /// tools, so nobody else may read it, and it belongs in no copy of the data.
    pub seal: PathBuf,
    pub memory: Memory,
    /// A checkpoint is taken when the log has grown by so many bytes.
    pub log: usize,
    pub space: Space,
    pub workers: Workers,
    pub gateways: Gateways,
    /// None if people and programs only come in through other machines.
    pub door: Option<Door>,
    /// Whoever wants to know what agents do here.
    pub watch: Option<Watch>,
}

/// Where the machines of a cluster are. It can't change yet.
#[derive(Clone, Debug)]
pub enum Cluster {
    /// This machine is all there is.
    Alone,
    Together {
        /// Where this machine listens for the others.
        listen: SocketAddr,
        /// Where each machine is found by the others, this one too.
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

impl Cluster {
    /// All members, and the links of the one with this id.
    fn join(self, id: NodeId) -> Result<(BTreeSet<NodeId>, Option<Links>)> {
        match self {
            Self::Alone => Ok((BTreeSet::from([id]), None)),
            Self::Together {
                listen,
                machines,
                keys,
            } => {
                let members = machines.keys().copied().collect();
                let listener = TcpListener::bind(listen).map_err(|source| Error::Listen {
                    address: listen,
                    source,
                })?;
                let links = Links::open(id, listener, machines, &keys)?;
                Ok((members, Some(links)))
            }
        }
    }
}

pub struct Server {
    id: NodeId,
    node: Node,
    /// None if this machine is alone.
    links: Option<Links>,
    journal: Crew,
    others: Crew,
    starts: Crew,
    shift: Shift,
    calls: Calls,
    inbox: Inbox,
    post: Post,
    seal: Arc<Seal>,
    desk: Option<Desk>,
    elsewhere: Elsewhere,
    askers: Askers,
    watcher: Watcher,
    health: Health,
    next_tick: Instant,
    /// When the next batch may begin beside others.
    next_batch: Instant,
    /// Whether to look then, because a batch might have begun by now.
    is_batch_late: bool,
    /// The directory, which goes last, after everything that uses it.
    _held: File,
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
            seal,
            memory,
            log,
            space,
            workers,
            gateways,
            door,
            watch,
        } = setup;
        let held = hold(&directory)?;
        let seal = Arc::new(Seal::read(&seal)?);
        let (members, links) = cluster.join(id)?;
        let health = Health::new(Room::new(directory.clone(), space));
        let config = Config {
            id,
            members,
            memory,
            log,
            history: Some(health.room.for_history()?),
            seed: random()?,
        };
        let (inbox, post) = Inbox::new()?;
        let lock = wait_for_the_last_ones(&directory)?;
        let mut node = Node::open(&directory, config)?;
        let calls = Calls::new(gateways, lock, seal.clone(), &mut node);
        let handle = Handle {
            post: post.clone(),
            seal: seal.clone(),
        };
        let now = Instant::now();
        Ok(Self {
            id,
            node,
            links,
            journal: Crew::new(Duty::Journal, BATCHES, &post)?,
            others: Crew::new(Duty::Other, OTHER_CHORES, &post)?,
            starts: Crew::new(Duty::Starts, START_CHORES, &post)?,
            shift: Shift::open(&directory, workers)?,
            calls,
            inbox,
            post,
            seal,
            desk: door.map(|door| Desk::open(door, handle)).transpose()?,
            elsewhere: Elsewhere::default(),
            askers: Askers::default(),
            watcher: Watcher::new(watch),
            health,
            next_tick: now + TICK,
            next_batch: now,
            is_batch_late: false,
            _held: held,
        })
    }

    pub fn handle(&self) -> Handle {
        Handle {
            post: self.post.clone(),
            seal: self.seal.clone(),
        }
    }

    /// Runs until it has [left](Handle::leave), or until something fails. The server then has to be
    /// opened again.
    pub fn run(mut self) -> Result<()> {
        while !self.may_end() {
            self.wait()?;
            self.node.set_time(now());
            self.hear()?;
            self.tick();
            self.act()?;
            self.begin_batch()?;
            if let Some(links) = &mut self.links {
                links.flush();
            }
            // Everything else is on its way by now.
            self.askers.read(self.node.rows());
        }
        Ok(())
    }

    fn may_end(&self) -> bool {
        let is_idle = || self.node.may_end() && self.calls.is_idle();
        self.health.may_end(is_idle)
    }

    /// Waits until something happens or is due.
    fn wait(&mut self) -> Result<()> {
        let left = Timespec::try_from(self.time_left()).map_err(io::Error::other)?;
        let mut fds = vec![self.inbox.poll_fd()];
        fds.extend(self.links.iter().flat_map(Links::poll_fds));
        let links = fds.len();
        fds.extend(self.calls.poll_fds());
        let calls = fds.len();
        fds.extend(self.shift.poll_fds());
        match event::poll(&mut fds, Some(&left)) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => return Err(io::Error::from(error).into()),
        }
        let ready: Vec<bool> = fds.iter().map(|fd| !fd.revents().is_empty()).collect();
        if let Some(own) = &mut self.links {
            own.woken(ready[1..links].iter().copied());
        }
        if ready[links..calls].contains(&true) {
            self.calls.woken();
        }
        Ok(())
    }

    /// How long the loop may wait if nothing happens.
    fn time_left(&self) -> Duration {
        if self.askers.has_readers() {
            return Duration::ZERO;
        }
        let until = |at: Instant| at.saturating_duration_since(Instant::now());
        let batch = self.is_batch_late.then(|| until(self.next_batch));
        let wake = self.node.next_wake();
        let wake = wake.map(|Time(wake)| Duration::from_millis(wake.saturating_sub(now().0)));
        let others = [batch, wake].into_iter().flatten();
        let first = self.next_tick.min(self.shift.due());
        others.fold(until(first), Duration::min)
    }

    /// Tells the node what happened. What the disks have done comes first, since it may let go what
    /// others wait for.
    fn hear(&mut self) -> Result<()> {
        for news in self.inbox.take() {
            match news {
                News::Done(hand, done) => {
                    match done {
                        Done::Node(done) => self.node.did(done),
                        Done::Steps(did) => self.shift.did(did),
                        Done::Measured(disk) => {
                            let surplus = self.health.room.measured(disk?, Instant::now());
                            self.node.shrink_history(surplus);
                        }
                    }
                    match hand.duty {
                        Duty::Journal => self.journal.is_back(hand),
                        Duty::Other => self.others.is_back(hand),
                        Duty::Starts => self.starts.is_back(hand),
                    }
                }
                News::Asked(question) => self.askers.ask(&mut self.node, question),
                News::Program(program) => self.shift.prepare(&self.node, program)?,
                News::Leave => self.health.leave(),
                News::Cluster(then) => {
                    then(cluster::view(self.id, &self.node, self.links.as_ref()));
                }
                News::Follow(agents) => {
                    if let Some(links) = &mut self.links {
                        links.tell_all(self.id, &Live::Follow(agents));
                    }
                }
            }
        }
        self.hear_others();
        self.calls
            .hear(&mut self.node, &mut self.watcher, |piece| {
                if let Some(links) = &mut self.links {
                    for machine in self.elsewhere.of(piece.attempt.call.agent) {
                        links.tell_live(machine, &Live::Piece(piece.clone()));
                    }
                }
                if let Some(desk) = &self.desk {
                    desk.piece(piece);
                }
            })?;
        Ok(self.shift.hear(&mut self.node, &mut self.watcher)?)
    }

    fn hear_others(&mut self) {
        let Some(links) = &mut self.links else {
            return;
        };
        let now = Instant::now();
        for (from, word) in links.receive(now) {
            match word {
                Word::Node(message) => self.node.receive(from, message),
                Word::Live(Live::Follow(agents)) => self.elsewhere.follow(from, agents, now),
                Word::Live(Live::Piece(piece)) => {
                    if let Some(desk) = &self.desk {
                        desk.piece(piece);
                    }
                }
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if now < self.next_tick {
            return;
        }
        self.watcher.catch_up();
        self.health.look(&self.shift, &mut self.node, now);
        if let Some(measure) = self.health.room.measure(self.node.unused(), now) {
            self.others.give(Chore::Measure(measure));
        }
        self.node.tick();
        self.journal.check();
        self.others.check();
        self.starts.check();
        if let Some(desk) = &mut self.desk {
            desk.check();
        }
        if let Some(links) = &mut self.links {
            links.greet(self.id, now);
            self.elsewhere.forget_old(now);
        }
        self.next_tick += TICK;
        if self.next_tick <= now {
            // Those that were missed don't come all at once, which would look like a silent leader.
            self.next_tick = now + TICK;
        }
    }

    /// Does what the node wants done, and what that leads to. The node looks once more at the end, so
    /// that nothing that it was told waits for the next time.
    fn act(&mut self) -> Result<()> {
        let mut actions = self.node.take_actions()?;
        loop {
            for action in actions {
                self.do_one(action)?;
            }
            self.calls.go_on(&mut self.node)?;
            self.begin_steps()?;
            actions = self.node.take_actions()?;
            if actions.is_empty() {
                return Ok(());
            }
        }
    }

    fn do_one(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Tell(to, message) => {
                if let Some(links) = &mut self.links {
                    links.tell(to, &message);
                }
            }
            Action::Answer(asker, answer) => self.askers.answer(asker, answer),
            Action::Do(chore) => self.others.give(Chore::Node(chore)),
            Action::Forget(job) => self.shift.forget(job),
            Action::Claim(attempt) => self.calls.claim(&mut self.node, attempt)?,
            Action::Call(errand) => self.calls.send(&mut self.node, &errand)?,
            Action::Stop(attempt) => self.calls.stop(&mut self.node, attempt),
            Action::Settled(caller, id) => {
                if let Some(desk) = &self.desk {
                    desk.settled(caller, id);
                }
            }
        }
        Ok(())
    }

    /// Gives the workers what they have room for.
    fn begin_steps(&mut self) -> Result<()> {
        self.shift.begin(&mut self.node)?;
        while let Some(chore) = self.shift.take_chore() {
            self.starts.give(Chore::Steps(chore));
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
            self.journal.give(Chore::Node(batch));
            self.next_batch = now + BETWEEN_BATCHES;
        }
        Ok(())
    }
}

/// Takes the directory for this server, as long as the file is open.
fn hold(directory: &Path) -> Result<File> {
    let file = File::open(directory)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            // A child that a server was about to start when it was killed has it for a moment.
            Err(TryLockError::WouldBlock) if start.elapsed() < LAST_CHILD => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => {
                let directory = directory.to_owned();
                return Err(Error::InUse { directory });
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

fn random() -> io::Result<[u8; 32]> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes)
}

/// Milliseconds since 1970, by this machine's clock.
fn now() -> Time {
    let passed = SystemTime::now().duration_since(UNIX_EPOCH);
    let millis = passed.map_or(0, |passed| passed.as_millis());
    Time(u64::try_from(millis).unwrap_or(u64::MAX))
}
