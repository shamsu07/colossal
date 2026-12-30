//! The node's side: which gateway makes which call, and what is known when one ends.
//!
//! - A gateway works for one owner of keys, and is never given to another.
//! - For each attempt that it is given, the pool says once what became of it.
//! - It says that a gateway has ended when the system has cleaned it up, and after all that
//!   became of its calls. Nothing of it can leave any more then.
//! - Nothing here waits. The caller polls [`Pool::poll_fds`] until [`Pool::due`], and then calls
//!   [`Pool::pump`].

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use std::{fmt, io, mem};

use colossal_core::{Attempt, BoundaryId, Evidence, GatewayId, Money};
use rustix::event::PollFd;

use crate::answer::LONGEST_PAUSE;
use crate::call::{Call, Piece, never_left};
use crate::wire::{Order, Report};

mod process;
#[cfg(test)]
mod tests;

use process::{Connection, Process};

/// Each open call has a thread and a connection of its own.
const MOST_OUT: usize = 1_000;
/// The requests that a gateway holds at once.
const MOST_BYTES: usize = 64 << 20;
/// A gateway that isn't ready by then never is.
const START: Duration = Duration::from_secs(10);
/// How soon to look again whether the system has cleaned up a process.
const LOOK: Duration = Duration::from_millis(5);
/// What a gateway says instead of an answer that is too long takes no more.
const WORD: u64 = 16;

/// What a pool works with.
#[derive(Debug)]
pub struct Setup {
    /// The `gateway` program.
    pub program: PathBuf,
    /// What the calls of one gateway may hold together of answers that are longer than 256 KiB, in
    /// bytes. When that is used up, calls wait for each other.
    pub answers: u64,
    /// Every gateway has this file open until the system has cleaned it up. So whoever gets a lock on
    /// it that the node had knows that all of them are gone.
    pub lock: File,
    /// A gateway without calls ends after this.
    pub idle: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// Only for those who watch: the whole answer comes at the end.
    Piece(Piece),
    /// What became of an attempt.
    Settled(Attempt, Evidence),
    /// An answer cost more than the most that was set aside, so a price or a limit of ours is
    /// wrong.
    Overcharged { attempt: Attempt, by: Money },
    /// It can surely send nothing any more.
    Ended(GatewayId),
}

pub struct Pool {
    setup: Setup,
    gateways: Vec<Gateway>,
    news: Vec<News>,
}

struct Gateway {
    id: GatewayId,
    owner: BoundaryId,
    process: Process,
    stage: Stage,
    waiting: VecDeque<Call>,
    out: HashMap<Attempt, Out>,
    /// When it last had something to do.
    used: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Starting {
        since: Instant,
    },
    Ready,
    /// Killed, or ended by itself. The system hasn't cleaned it up yet, and may have by then.
    Ending {
        look: Instant,
    },
}

/// What to hold a gateway to for a call that it makes.
struct Out {
    worst: Money,
    room: u64,
    bytes: usize,
}

/// A gateway said what no gateway of ours says.
#[derive(Debug)]
struct Broken;

impl Pool {
    pub fn new(setup: Setup) -> Self {
        Self {
            setup,
            gateways: Vec::new(),
            news: Vec::new(),
        }
    }

    /// The gateway that makes this owner's calls now, if there is one. To ask for it is to use it.
    pub fn gateway(&mut self, owner: BoundaryId) -> Option<GatewayId> {
        let mut gateways = self.gateways.iter_mut();
        let gateway = gateways.find(|gateway| gateway.owner == owner && !gateway.is_ending())?;
        gateway.used = Instant::now();
        Some(gateway.id)
    }

    /// Starts one for an owner that has none. `name` gives it a name that no gateway ever had.
    pub fn start(
        &mut self,
        owner: BoundaryId,
        name: impl FnOnce() -> GatewayId,
    ) -> io::Result<GatewayId> {
        let process = Process::start(&self.setup)?;
        let id = name();
        let gateway = Gateway::new(id, owner, process, Instant::now());
        self.gateways.push(gateway);
        Ok(id)
    }

    /// Whether this gateway would begin another call at once. What is sent all the same is kept
    /// here, with its request, so better keep it where that is.
    pub fn has_room(&self, gateway: GatewayId) -> bool {
        let mut gateways = self.gateways.iter();
        gateways
            .find(|other| other.id == gateway)
            .is_some_and(Gateway::has_room)
    }

    /// Those that are ready and have no calls, the longest unused first.
    pub fn idle(&self) -> Vec<GatewayId> {
        let idle = |gateway: &&Gateway| gateway.stage == Stage::Ready && gateway.is_idle();
        let mut idle: Vec<_> = self.gateways.iter().filter(idle).collect();
        idle.sort_by_key(|gateway| gateway.used);
        idle.into_iter().map(|gateway| gateway.id).collect()
    }

    /// Ends a gateway, whatever it is doing.
    pub fn end(&mut self, gateway: GatewayId) {
        let mut gateways = self.gateways.iter_mut();
        if let Some(gateway) = gateways.find(|other| other.id == gateway) {
            gateway.end(Instant::now());
        }
    }

    /// Has the call made by this gateway and no other. If it is gone, the call surely never leaves.
    pub fn send(&mut self, gateway: GatewayId, call: Call) {
        let mut gateways = self.gateways.iter_mut();
        match gateways.find(|other| other.id == gateway) {
            Some(gateway) => {
                gateway.waiting.push_back(call);
                gateway.dispatch();
            }
            None => self.news.push(News::Settled(call.attempt, never_left())),
        }
    }

    /// Ends the attempt, wherever it is. What became of it comes as usual.
    pub fn stop(&mut self, attempt: Attempt) {
        for gateway in &mut self.gateways {
            let mut waiting = gateway.waiting.iter();
            if let Some(index) = waiting.position(|call| call.attempt == attempt) {
                gateway.waiting.remove(index);
                self.news.push(News::Settled(attempt, never_left()));
            } else if gateway.out.contains_key(&attempt) && gateway.stage == Stage::Ready {
                gateway.process.send(&Order::Stop(attempt));
            }
        }
    }

    pub fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        let gateways = self.gateways.iter();
        let living = gateways.filter(|gateway| !gateway.is_ending());
        living.map(|gateway| gateway.process.poll_fd())
    }

    /// When to call [`Self::pump`] even if no gateway has said anything. None if there is no need.
    pub fn due(&self) -> Option<Instant> {
        if !self.news.is_empty() {
            return Some(Instant::now());
        }
        let gateways = self.gateways.iter();
        let dues = gateways.filter_map(|gateway| match gateway.stage {
            Stage::Starting { since } => Some(since + START),
            Stage::Ready if gateway.is_idle() => Some(gateway.used + self.setup.idle),
            Stage::Ready => None,
            Stage::Ending { look } => Some(look),
        });
        dues.min()
    }

    /// Hears what the gateways have to say, and ends those that nobody needs.
    pub fn pump(&mut self) -> Vec<News> {
        let now = Instant::now();
        for gateway in &mut self.gateways {
            gateway.pump(now, self.setup.idle, &mut self.news);
        }
        let news = &mut self.news;
        self.gateways.retain_mut(|gateway| {
            if !gateway.is_ending() {
                return true;
            }
            let is_gone = gateway.process.has_ended();
            if is_gone {
                gateway.settle_all(news);
            } else {
                gateway.stage = Stage::Ending { look: now + LOOK };
            }
            !is_gone
        });
        mem::take(&mut self.news)
    }
}

impl Gateway {
    fn new(id: GatewayId, owner: BoundaryId, process: Process, now: Instant) -> Self {
        Self {
            id,
            owner,
            process,
            stage: Stage::Starting { since: now },
            waiting: VecDeque::new(),
            out: HashMap::new(),
            used: now,
        }
    }

    fn is_ending(&self) -> bool {
        matches!(self.stage, Stage::Ending { .. })
    }

    fn is_idle(&self) -> bool {
        self.out.is_empty() && self.waiting.is_empty()
    }

    fn pump(&mut self, now: Instant, idle: Duration, news: &mut Vec<News>) {
        if self.is_ending() {
            return;
        }
        let connection = self.process.exchange();
        let heard = self.hear(now, news);
        let is_late = match self.stage {
            Stage::Starting { since } => now >= since + START,
            Stage::Ready => self.is_idle() && now >= self.used + idle,
            Stage::Ending { .. } => false,
        };
        if connection == Connection::Closed || heard.is_err() || is_late {
            self.end(now);
        }
        self.dispatch();
    }

    fn end(&mut self, now: Instant) {
        self.process.kill();
        self.stage = Stage::Ending { look: now };
    }

    fn hear(&mut self, now: Instant, news: &mut Vec<News>) -> Result<(), Broken> {
        while let Some(report) = self.process.take_report().map_err(|_| Broken)? {
            match (report, self.stage) {
                (Report::Ready, Stage::Starting { .. }) => {
                    self.stage = Stage::Ready;
                    self.used = now;
                }
                (Report::Piece(piece), Stage::Ready) if self.out.contains_key(&piece.attempt) => {
                    news.push(News::Piece(piece));
                }
                (Report::Ended(attempt, evidence), Stage::Ready) => {
                    let out = self.out.remove(&attempt).ok_or(Broken)?;
                    match out.check(evidence) {
                        Ok((evidence, by)) => {
                            if by > Money::ZERO {
                                news.push(News::Overcharged { attempt, by });
                            }
                            news.push(News::Settled(attempt, evidence));
                        }
                        Err(broken) => {
                            self.out.insert(attempt, out);
                            return Err(broken);
                        }
                    }
                    self.used = now;
                }
                (Report::Ready | Report::Piece(_) | Report::Ended(..), _) => return Err(Broken),
            }
        }
        Ok(())
    }

    fn dispatch(&mut self) {
        while self.stage == Stage::Ready
            && let Some(call) = self.waiting.front()
            && self.has_place(call.request.len())
            && let Some(call) = self.waiting.pop_front()
        {
            let out = Out {
                worst: call.terms.worst,
                room: call.terms.room,
                bytes: call.request.len(),
            };
            self.out.insert(call.attempt, out);
            self.process.send(&Order::Call(Box::new(call)));
        }
    }

    fn has_place(&self, bytes: usize) -> bool {
        let held = self.out.values().map(|out| out.bytes).sum::<usize>();
        self.out.is_empty() || self.out.len() < MOST_OUT && held + bytes <= MOST_BYTES
    }

    fn has_room(&self) -> bool {
        let waiting = self.waiting.iter().map(|call| call.request.len());
        let held = self.out.values().map(|out| out.bytes).chain(waiting);
        self.out.len() + self.waiting.len() < MOST_OUT && held.sum::<usize>() < MOST_BYTES
    }

    /// Nobody knows how far the calls came that it was given. The others never left.
    fn settle_all(&mut self, news: &mut Vec<News>) {
        let lost = self.out.drain();
        news.extend(lost.map(|(attempt, _)| News::Settled(attempt, Evidence::Lost)));
        let waiting = self.waiting.drain(..);
        news.extend(waiting.map(|call| News::Settled(call.attempt, never_left())));
        news.push(News::Ended(self.id));
    }
}

impl Out {
    /// What counts of the evidence, and by how much it cost more than it should.
    fn check(&self, evidence: Evidence) -> Result<(Evidence, Money), Broken> {
        let (evidence, cost) = match evidence {
            Evidence::Answered { answer, cost } => {
                let len = u64::try_from(answer.len()).map_err(|_| Broken)?;
                if len > self.room.max(WORD) {
                    return Err(Broken);
                }
                (Evidence::Answered { answer, cost }, cost)
            }
            Evidence::Failed { cost, pause } => {
                let pause = pause.min(LONGEST_PAUSE);
                (Evidence::Failed { cost, pause }, cost)
            }
            Evidence::Lost => (Evidence::Lost, Money::ZERO),
            // Only a look-up or a person can say so.
            Evidence::NotDone { .. } => return Err(Broken),
        };
        Ok((evidence, Money(cost.0.saturating_sub(self.worst.0))))
    }
}

impl fmt::Debug for Pool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Pool")
            .field("gateways", &self.gateways.len())
            .finish_non_exhaustive()
    }
}
