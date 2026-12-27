//! The connections to the other machines. A machine speaks only on those that it began, and hears
//! only on those that it let in. Whatever can't be sent now is lost, which the nodes expect.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use colossal_node::{Message, NodeId};
use rustix::event::{PollFd, PollFlags};

use super::connection::{Connection, Word, dial, frame, prepare};
use super::keys::Keys;
use super::live::Live;
use super::{Error, Result};

/// How long to wait before another try to reach a machine.
const AGAIN: Duration = Duration::from_secs(1);
/// A machine that says nothing for so long may be gone. One that lost its power closes no
/// connection, and when it is back, TCP can take a minute to notice.
const SILENCE: Duration = Duration::from_secs(5);
/// How often a machine says that it is there. Those that follow have nothing else for each other.
const GREETING: Duration = Duration::from_secs(1);
/// Connections whose other end hasn't proved yet who it is.
const MOST_STRANGERS: usize = 64;
/// Connections from one machine. More than two are left from before it started again.
const MOST_FROM_ONE: usize = 4;

pub(super) struct Links {
    keys: Keys,
    /// Of all machines, this one too.
    addresses: BTreeMap<NodeId, SocketAddr>,
    listener: TcpListener,
    /// Whether someone may wait to be let in.
    is_called: bool,
    /// Nobody can be let in before then, for lack of open files.
    closed_until: Instant,
    /// Those that were let in, the latest last.
    from: Vec<Link>,
    to: BTreeMap<(NodeId, Lane), Link>,
    /// When each was last begun.
    begun: BTreeMap<(NodeId, Lane), Instant>,
    /// When each machine last said something.
    heard: BTreeMap<NodeId, Instant>,
    next_greeting: Instant,
    /// Why each machine can't be reached, as far as it was reported.
    troubles: BTreeMap<NodeId, String>,
}

/// Copies and what models say have a connection of their own, so that what else there is to say never
/// waits behind them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Lane {
    Talk,
    Bulk,
}

struct Link {
    connection: Connection,
    /// Whether there may be something to read.
    is_ready: bool,
}

impl Links {
    /// The links of machine `id`, which listens at this address.
    pub(super) fn open(
        id: NodeId,
        listen: SocketAddr,
        addresses: BTreeMap<NodeId, SocketAddr>,
        keys: &Path,
    ) -> Result<Self> {
        let keys = Keys::open(keys, id, &addresses.keys().copied().collect())?;
        let listener = TcpListener::bind(listen).map_err(|source| Error::Listen {
            address: listen,
            source,
        })?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            keys,
            addresses,
            listener,
            is_called: false,
            closed_until: Instant::now(),
            from: Vec::new(),
            to: BTreeMap::new(),
            begun: BTreeMap::new(),
            heard: BTreeMap::new(),
            next_greeting: Instant::now(),
            troubles: BTreeMap::new(),
        })
    }

    /// What to wait for. [`woken`](Self::woken) wants to hear of each of them in the same order.
    pub(super) fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        let links = self.from.iter().chain(self.to.values());
        let links = links.map(|link| {
            let connection = &link.connection;
            PollFd::new(connection.stream(), connection.interest())
        });
        let calls = if self.is_open() {
            PollFlags::IN
        } else {
            PollFlags::empty()
        };
        [PollFd::new(&self.listener, calls)]
            .into_iter()
            .chain(links)
    }

    /// Whether anyone is let in now.
    fn is_open(&self) -> bool {
        let strangers = self.from.iter().filter(|link| link.is_stranger());
        strangers.count() < MOST_STRANGERS && Instant::now() >= self.closed_until
    }

    pub(super) fn woken(&mut self, ready: impl IntoIterator<Item = bool>) {
        let links = self.from.iter_mut().chain(self.to.values_mut());
        let links = links.map(|link| &mut link.is_ready);
        for (is_ready, now) in [&mut self.is_called].into_iter().chain(links).zip(ready) {
            *is_ready = now;
        }
    }

    /// What the other machines have said.
    pub(super) fn receive(&mut self, now: Instant) -> Vec<(NodeId, Word)> {
        if self.is_called {
            self.let_in();
        }
        let mut heard = Vec::new();
        self.from.retain_mut(|link| {
            let Ok(words) = link.receive(&self.keys, now) else {
                return false;
            };
            if let (Some(machine), Some(words)) = (link.connection.machine(), words) {
                self.heard.insert(machine, now);
                heard.extend(words.into_iter().map(|word| (machine, word)));
            }
            true
        });
        self.end_old_ones();
        self.watch_own(now);
        heard
    }

    fn let_in(&mut self) {
        while self.is_open() {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let link =
                        prepare(&stream).and_then(|()| Ok(Link::new(stream, self.keys.accept()?)));
                    // Whoever is gone already is no reason to keep others out.
                    self.from.extend(link);
                }
                Err(error) => match error.kind() {
                    ErrorKind::WouldBlock => break,
                    ErrorKind::Interrupted | ErrorKind::ConnectionAborted => {}
                    _ => self.closed_until = Instant::now() + AGAIN,
                },
            }
        }
    }

    /// Ends the oldest connections of a machine that has too many.
    fn end_old_ones(&mut self) {
        let mut counts: BTreeMap<NodeId, usize> = BTreeMap::new();
        for machine in self.from.iter().filter_map(|it| it.connection.machine()) {
            *counts.entry(machine).or_default() += 1;
        }
        self.from.retain(|link| {
            let machine = link.connection.machine();
            let count = machine.and_then(|machine| counts.get_mut(&machine));
            let Some(count) = count.filter(|count| **count > MOST_FROM_ONE) else {
                return true;
            };
            *count -= 1;
            false
        });
    }

    /// Goes on with the connections that this machine began, and gives up those that are of no use.
    fn watch_own(&mut self, now: Instant) {
        let broken = self.to.extract_if(.., |key, link| {
            let (machine, _) = *key;
            let last = self.begun.get(key).max(self.heard.get(&machine));
            let outcome = if last.is_none_or(|last| now.duration_since(*last) >= SILENCE) {
                Err(ErrorKind::TimedOut.into())
            } else {
                link.go_on(&self.keys, now, machine)
            };
            if !link.is_stranger() {
                self.troubles.remove(&machine);
            }
            report(
                &mut self.troubles,
                (machine, self.addresses[&machine]),
                outcome,
            )
        });
        broken.for_each(drop);
    }

    /// Lets the others know now and then that this machine, which has this id, is there.
    pub(super) fn greet(&mut self, id: NodeId, now: Instant) {
        if now < self.next_greeting {
            return;
        }
        self.next_greeting = now + GREETING;
        for other in self.others(id) {
            self.begin((other, Lane::Talk));
            if let Some(link) = self.to.get_mut(&(other, Lane::Talk)) {
                link.connection.greet();
            }
        }
    }

    /// All machines but this one, which has this id.
    fn others(&self, id: NodeId) -> Vec<NodeId> {
        let all = self.addresses.keys().copied();
        all.filter(|other| *other != id).collect()
    }

    /// Where each machine is, and whether it has said something lately.
    pub(super) fn machines(
        &self,
        now: Instant,
    ) -> impl Iterator<Item = (NodeId, SocketAddr, bool)> {
        self.addresses.iter().map(move |(id, address)| {
            let heard = self.heard.get(id);
            let is_there = heard.is_some_and(|heard| now.duration_since(*heard) < SILENCE);
            (*id, *address, is_there)
        })
    }

    /// Sends a message soon, or loses it.
    pub(super) fn tell(&mut self, to: NodeId, message: &Message) {
        let lane = if message.is_bulk() {
            Lane::Bulk
        } else {
            Lane::Talk
        };
        self.send((to, lane), &message.encode());
    }

    /// The same for what goes past the node.
    pub(super) fn tell_live(&mut self, to: NodeId, live: &Live) {
        let lane = match live {
            Live::Follow(_) => Lane::Talk,
            Live::Piece(_) => Lane::Bulk,
        };
        self.send((to, lane), &frame(live));
    }

    /// The same for all machines but this one, which has this id.
    pub(super) fn tell_all(&mut self, id: NodeId, live: &Live) {
        for other in self.others(id) {
            self.tell_live(other, live);
        }
    }

    fn send(&mut self, way: (NodeId, Lane), frame: &[u8]) {
        self.begin(way);
        if let Some(link) = self.to.get_mut(&way) {
            link.connection.send(frame);
        }
    }

    /// Begins a connection if there is none, unless the last try was a moment ago.
    fn begin(&mut self, (to, lane): (NodeId, Lane)) {
        let is_too_soon = |at: &Instant| at.elapsed() < AGAIN;
        if self.to.contains_key(&(to, lane)) || self.begun.get(&(to, lane)).is_some_and(is_too_soon)
        {
            return;
        }
        let Some(address) = self.addresses.get(&to) else {
            return;
        };
        self.begun.insert((to, lane), Instant::now());
        let link = dial(address).and_then(|stream| Ok(Link::new(stream, self.keys.connect(to)?)));
        match link {
            Ok(link) => {
                self.to.insert((to, lane), link);
            }
            Err(error) => {
                report(&mut self.troubles, (to, *address), Err(error));
            }
        }
    }

    /// Writes what the network takes now.
    pub(super) fn flush(&mut self) {
        self.from.retain_mut(|link| link.connection.flush().is_ok());
        let broken = self.to.extract_if(.., |(machine, _), link| {
            report(
                &mut self.troubles,
                (*machine, self.addresses[machine]),
                link.connection.flush(),
            )
        });
        broken.for_each(drop);
    }
}

impl Link {
    fn new(stream: TcpStream, session: rustls::Connection) -> Self {
        Self {
            connection: Connection::new(stream, session),
            is_ready: true,
        }
    }

    fn is_stranger(&self) -> bool {
        self.connection.machine().is_none()
    }

    fn receive(&mut self, keys: &Keys, now: Instant) -> io::Result<Option<Vec<Word>>> {
        if self.connection.is_late(now) {
            return Err(ErrorKind::TimedOut.into());
        }
        if !std::mem::take(&mut self.is_ready) {
            return Ok(None);
        }
        self.connection.receive(keys)
    }

    /// Reads what there is on a connection that this machine began to `machine`, on which nobody else
    /// has anything to say.
    fn go_on(&mut self, keys: &Keys, now: Instant, machine: NodeId) -> io::Result<()> {
        let words = self.receive(keys, now)?;
        let is_right = self.connection.machine().is_none_or(|it| it == machine);
        if is_right && words.is_none() {
            Ok(())
        } else {
            Err(ErrorKind::PermissionDenied.into())
        }
    }
}

/// Says why a connection to a machine failed, but not the same twice in a row. True if it did.
fn report(
    troubles: &mut BTreeMap<NodeId, String>,
    (machine, address): (NodeId, SocketAddr),
    outcome: io::Result<()>,
) -> bool {
    let Err(error) = outcome else {
        return false;
    };
    let trouble = match error.kind() {
        ErrorKind::ConnectionRefused => "nobody listens there".to_owned(),
        ErrorKind::TimedOut => "it doesn't answer".to_owned(),
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => {
            "there is no way to it".to_owned()
        }
        ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof => {
            "it hung up".to_owned()
        }
        _ => error.to_string(),
    };
    if troubles.get(&machine) != Some(&trouble) {
        eprintln!(
            "no connection to machine {} at {address}: {trouble}",
            machine.0
        );
        troubles.insert(machine, trouble);
    }
    true
}

#[cfg(test)]
mod tests;
